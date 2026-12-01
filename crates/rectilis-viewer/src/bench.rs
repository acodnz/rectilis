// SPDX-License-Identifier: MIT OR Apache-2.0
//! The benchmark mode (Task 21): a script of view moves played on the real window, headless or
//! on screen, and what it took.
//!
//! `rectilis-view --bench SCRIPT --json OUT FILE` runs [`ViewerApp`] (its [`Document`], tile
//! scheduler and renderer, and egui around them) in an offscreen frame loop paced at 60 frames a
//! second; `--bench-window` runs the same script in a real eframe window. Between frames the
//! script moves the view as a user would ([`ViewerApp::set_camera`], [`ViewerApp::fit_view`]),
//! and after each frame what the frame drew is looked at ([`ViewerApp::frame_summary`]).
//!
//! **What is timed.** Headless, a frame's CPU work is egui's run of the window, its tessellation
//! and the encoding of the frame, the canvas's `prepare` included (`frame_ms`); the wait for the
//! GPU after it is `gpu_ms`, and is not part of it. In a window, eframe owns the frame: the
//! frame interval (`egui::InputState::unstable_dt`) is recorded instead, with the window's own
//! work and the canvas callback's CPU time (`prepare_ms`). Every count of frames is checked
//! against the callbacks that ran (`callback_frames`), and settled views are read back and must
//! not be blank (`nonblank_px`), because Task 0 saw window frame intervals that could not have
//! drawn anything.
//!
//! **The timeline**, in milliseconds from the open, each the end of the first frame for which it
//! held:
//! - `open_ms`: the first source (a preview, or the index) is in the window.
//! - `first_outline_ms`: a drawn scene has a cell outline.
//! - `tops_outlined_ms` (G1a): the box of the top cell drawn is known and a drawn scene holds an
//!   outline. The window draws one top, the largest of the source's tops, so this is that top;
//!   `tops` says how many tops the source listed then.
//! - `tops_outlined_complete_ms`: the same in a *complete frame* (every visible tile drawn in its
//!   own scene, nothing waiting for an upload).
//! - `tops_decoded_ms`: a complete frame of a source in which that top is decoded and every cell
//!   it places has a box (its children's outlines are drawn).
//! - `first_density_ms`: a drawn scene has coverage blocks of a layer (a density view; the
//!   neutral blocks of cells drawn as their boxes do not count).
//! - `first_complete_ms`: the index is the source and the view is settled
//!   ([`ViewerApp::settled`]): the first complete view.
//! - `ready_ms`: the document is ready (the index is in use).
//!
//! The window draws the largest top cell, so "the top" is that one. A settle is timed from the
//! end of the frame that made the last move to the end of the first complete frame (`ms`), and
//! to the end of the first frame for which [`ViewerApp::settled`] holds (`idle_ms`): complete
//! and the scheduler idle, which includes the margin of tiles it fetches around the view.
//!
//! [`Document`]: crate::document::Document
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::{self, RenderState, ScreenDescriptor};
use rectilis_geom::{Point, Rect};
use rectilis_index::build::Phase;
use rectilis_index::findings::Flag;
use rectilis_index::pick::{PairKind, Unmeasured};
use rectilis_index::units;
use serde::{Deserialize, Serialize};

use crate::app::{BACKGROUND, EGUI_SAMPLES, ViewerApp, ViewerArgs};
use crate::document::DocState;
use crate::gpu::block_on;
use crate::gpu::offscreen::read_rgba;
use crate::record::{RecordSummary, Recorder};
use crate::scheduler::SchedStats;
use crate::source::DataSource;
use crate::tilekey::level_for_scale;
use crate::ui::canvas::CanvasResources;
use crate::ui::measure::{SNAP_PX, SnapRequest, Snapper};

/// The window's size when none is given, in points.
pub const DEFAULT_SIZE: [u32; 2] = [1600, 1000];

/// The pace of the headless frame loop: a 60 Hz display.
const FRAME: Duration = Duration::from_micros(16_667);

/// The most steps a script may expand to.
const MAX_STEPS: usize = 1_000_000;

/// A frame interval over this counts against G3's windowed gate.
const SLOW_INTERVAL_MS: f64 = 25.0;

/// Frames of a window whose interval is not counted: the first ones, while the window opens.
const WARM_FRAMES: u64 = 3;

fn d_fit() -> f64 {
    3600.0
}
fn d_settle() -> f64 {
    60.0
}
fn d_ready() -> f64 {
    4.0 * 3600.0
}
fn d_snap() -> f64 {
    60.0
}
fn d_close() -> f64 {
    4.0 * 3600.0
}

// ---------------------------------------------------------------------------------------
// The script.
// ---------------------------------------------------------------------------------------

/// One step of a script. Moves take frames; the waits take as many frames as they need.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// Fits the view to the top cell, once its box is known (waiting up to `timeout_s`).
    Fit {
        #[serde(default = "d_fit")]
        timeout_s: f64,
    },
    /// Zooms by `factor`, spread evenly over `frames` frames, about the middle of the canvas, or
    /// with `"about": "content"` about the drawn pixel nearest the middle in the last settled
    /// view read back (the middle when none was), so that zooming in stays on geometry instead of
    /// going down into an empty part of the die.
    Zoom {
        factor: f64,
        frames: u32,
        #[serde(default)]
        about: About,
    },
    /// Moves the content by `x` and `y` canvas widths and heights (right and down), over
    /// `frames` frames.
    Pan { x: f64, y: f64, frames: u32 },
    /// Fits the view to a box: `rect` in database units `[x0, y0, x1, y1]`, or `fraction` of the
    /// top cell's box (0 to 1 from its lower left corner).
    Window {
        #[serde(default)]
        rect: Option<[i64; 4]>,
        #[serde(default)]
        fraction: Option<[f64; 4]>,
    },
    /// Draws frames until the view is settled, and times it. Not settled by `timeout_s` is
    /// recorded as timed out, and the script goes on.
    Settle {
        #[serde(default = "d_settle")]
        timeout_s: f64,
    },
    /// Draws frames until the index is in use.
    WaitReady {
        #[serde(default = "d_ready")]
        timeout_s: f64,
    },
    /// Draws frames for this long.
    Wait { seconds: f64 },
    /// Asks for a snap at the middle of the canvas, as the ruler does, and times its answer.
    Snap {
        #[serde(default = "d_snap")]
        timeout_s: f64,
    },
    /// Measures the width or the gap at `at` (database units; the middle of the canvas when left
    /// out) as `W` does, on each layer shown, and records the answer and how long it took.
    Measure {
        #[serde(default)]
        at: Option<[i64; 2]>,
        #[serde(default = "d_snap")]
        timeout_s: f64,
    },
    /// Closes the document, at once or when the build reaches `phase` (`probe`, `scan`,
    /// `hierarchy`, `instances`, `tiles` or `publish`), and times the close. The last step.
    Close {
        #[serde(default)]
        phase: Option<String>,
        #[serde(default = "d_close")]
        timeout_s: f64,
    },
    /// `steps`, `times` over.
    Repeat { times: u32, steps: Vec<Step> },
}

/// A benchmark script: `{"steps": [...]}`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    pub steps: Vec<Step>,
}

/// What a zoom is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum About {
    #[default]
    Centre,
    Content,
}

fn phase_named(name: &str) -> Option<Phase> {
    Some(match name {
        "probe" => Phase::Probe,
        "scan" => Phase::Scan,
        "hierarchy" => Phase::Hierarchy,
        "instances" => Phase::Instances,
        "tiles" => Phase::Tiles,
        "publish" => Phase::Publish,
        _ => return None,
    })
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Probe => "probe",
        Phase::Scan => "scan",
        Phase::Hierarchy => "hierarchy",
        Phase::Instances => "instances",
        Phase::Tiles => "tiles",
        Phase::Publish => "publish",
    }
}

fn check_time(what: &str, s: f64) -> Result<(), String> {
    if s.is_finite() && s > 0.0 && s <= 1e6 {
        Ok(())
    } else {
        Err(format!(
            "{what} must be a positive number of seconds, not {s}"
        ))
    }
}

fn check_frames(frames: u32) -> Result<(), String> {
    if (1..=100_000).contains(&frames) {
        Ok(())
    } else {
        Err(format!("frames must be 1 to 100000, not {frames}"))
    }
}

fn check(step: &Step) -> Result<(), String> {
    match step {
        Step::Fit { timeout_s }
        | Step::Settle { timeout_s }
        | Step::WaitReady { timeout_s }
        | Step::Snap { timeout_s }
        | Step::Measure { timeout_s, .. } => check_time("timeout_s", *timeout_s),
        Step::Wait { seconds } => check_time("seconds", *seconds),
        Step::Zoom { factor, frames, .. } => {
            if !(factor.is_finite() && *factor > 0.0) {
                return Err(format!("a zoom factor must be positive, not {factor}"));
            }
            check_frames(*frames)
        }
        Step::Pan { x, y, frames } => {
            if !(x.is_finite() && y.is_finite() && x.abs() <= 1e3 && y.abs() <= 1e3) {
                return Err(format!("a pan must be finite canvas sizes, not {x}, {y}"));
            }
            check_frames(*frames)
        }
        Step::Window { rect, fraction } => match (rect, fraction) {
            (Some([x0, y0, x1, y1]), None) if x0 < x1 && y0 < y1 => Ok(()),
            (None, Some([x0, y0, x1, y1]))
                if [x0, y0, x1, y1].iter().all(|v| v.is_finite()) && x0 < x1 && y0 < y1 =>
            {
                Ok(())
            }
            _ => Err("a window is one non-empty `rect` or `fraction`".to_string()),
        },
        Step::Close { phase, timeout_s } => {
            check_time("timeout_s", *timeout_s)?;
            match phase.as_deref() {
                Some(p) if phase_named(p).is_none() => Err(format!(
                    "no build phase {p:?}: probe, scan, hierarchy, instances, tiles or publish"
                )),
                _ => Ok(()),
            }
        }
        Step::Repeat { times, steps } => {
            if *times == 0 || steps.is_empty() {
                return Err("a repeat needs times of at least 1 and some steps".to_string());
            }
            steps.iter().try_for_each(check)
        }
    }
}

fn expand_into(steps: &[Step], out: &mut Vec<Step>) -> Result<(), String> {
    for step in steps {
        match step {
            Step::Repeat { times, steps } => {
                for _ in 0..*times {
                    expand_into(steps, out)?;
                }
            }
            s => {
                if out.len() >= MAX_STEPS {
                    return Err(format!("the script expands to more than {MAX_STEPS} steps"));
                }
                out.push(s.clone());
            }
        }
    }
    Ok(())
}

impl Script {
    /// Reads a script, or says what is wrong with it.
    pub fn parse(text: &str) -> Result<Script, String> {
        let script: Script =
            serde_json::from_str(text).map_err(|e| format!("not a bench script: {e}"))?;
        if script.steps.is_empty() {
            return Err("the script has no steps".to_string());
        }
        script.steps.iter().try_for_each(check)?;
        let mut flat = Vec::new();
        expand_into(&script.steps, &mut flat)?;
        if let Some(i) = flat.iter().position(|s| matches!(s, Step::Close { .. }))
            && i + 1 != flat.len()
        {
            return Err("close must be the last step".to_string());
        }
        Ok(script)
    }

    /// The steps with every repeat written out.
    pub fn expanded(&self) -> Vec<Step> {
        let mut out = Vec::new();
        // `parse` has checked that this fits.
        let _ = expand_into(&self.steps, &mut out);
        out
    }
}

// ---------------------------------------------------------------------------------------
// The report.
// ---------------------------------------------------------------------------------------

/// Percentiles of a set of times, in milliseconds (nearest rank).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Stats {
    pub count: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Stats {
    pub fn of(values: &[f64]) -> Stats {
        if values.is_empty() {
            return Stats::default();
        }
        let mut v = values.to_vec();
        v.sort_by(f64::total_cmp);
        let rank = |p: f64| {
            let i = ((p / 100.0) * v.len() as f64).ceil() as usize;
            v[i.clamp(1, v.len()) - 1]
        };
        Stats {
            count: v.len(),
            mean: v.iter().sum::<f64>() / v.len() as f64,
            p50: rank(50.0),
            p95: rank(95.0),
            p99: rank(99.0),
            max: v[v.len() - 1],
        }
    }
}

/// The frame intervals of a window.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Intervals {
    pub ms: Stats,
    /// Intervals over 25 ms, and their share of those counted.
    pub over_25ms: usize,
    pub share_over_25ms: f64,
    /// Intervals not counted: the first frames, the frame after each readback, and frames that
    /// were not presented.
    pub excluded: usize,
}

/// One settle.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettleRecord {
    /// The move it followed: `fit`, `zoom_in`, `zoom_out`, `pan`, `window` or `none`.
    pub label: String,
    /// The tile level of the view (smaller is finer).
    pub level: i8,
    /// To the first complete frame: every visible tile drawn by its own exact scene, nothing
    /// waiting to be uploaded. What the user sees settle (G3).
    pub ms: f64,
    /// Not complete within the step's timeout (`ms` is then the timeout).
    pub timed_out: bool,
    /// To the window's own `settled`: complete, and the scheduler idle, the margin of tiles it
    /// fetches around the view included. The step ends here (or at its timeout).
    pub idle_ms: f64,
    pub idle_timed_out: bool,
    /// The index was in use when the settle began.
    pub ready: bool,
    /// Queries asked for and scenes made from the start of the move it followed to its end.
    pub requested: u64,
    pub completed: u64,
    /// Exact draws and stand-in draws in the frame that ended it.
    pub exact: usize,
    pub stand_ins: usize,
    /// The scheduler's mean time of its last 32 queries, and its workers, at the end.
    pub query_ms: f64,
    pub workers: usize,
}

/// The settles at one level.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LevelSettles {
    pub level: i8,
    pub ms: Stats,
    pub timed_out: usize,
    pub idle_ms: Stats,
}

/// One snap.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SnapRecord {
    pub level: i8,
    pub ms: f64,
    pub answered: bool,
    pub timed_out: bool,
    pub truncated: bool,
}

/// The findings panel as the run left it: the file, its tree of categories and rules with their
/// counts, and how much of it is reviewed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FindingsRecord {
    pub file: String,
    pub findings: usize,
    /// Findings the review marks, and of those the waived.
    pub reviewed: usize,
    pub waived: usize,
    /// Every branch, parents first: its path, the findings at or under it and at exactly it.
    pub tree: Vec<BranchRecord>,
    /// Why the review beside the file could not be read, when it could not.
    pub review_error: Option<String>,
}

/// One branch of the findings tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BranchRecord {
    pub path: Vec<String>,
    pub under: u64,
    pub here: u64,
}

/// One measure, as the viewer's `W` answers it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MeasureRecord {
    /// The point, in database units.
    pub at: [i64; 2],
    pub ms: f64,
    pub timed_out: bool,
    /// Why it failed, when it did.
    pub error: Option<String>,
    /// One per layer measured, in the core's order: widths first, then the nearer.
    pub pairs: Vec<PairRecord>,
    /// The layers not measured, and why (`off_axis` or `beyond_reach`).
    pub unmeasured: Vec<UnmeasuredRecord>,
}

/// One layer's width or gap, with its two facing edges.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PairRecord {
    /// `width` or `gap`.
    pub kind: &'static str,
    pub layer: u64,
    pub datatype: u64,
    pub distance: u64,
    /// The distance in micrometres, as every surface writes it.
    pub distance_um: String,
    pub first: [[i64; 2]; 2],
    pub second: [[i64; 2]; 2],
}

/// A layer not measured.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UnmeasuredRecord {
    pub layer: u64,
    pub datatype: u64,
    pub why: &'static str,
}

/// How far the skeleton's prepass had got.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Prepass {
    pub decoded: u32,
    pub skipped: u32,
    pub total: u32,
    pub bytes: u64,
}

/// The workers of the build, the prepass and the scheduler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Threads {
    /// The build's own pool (`IndexOptions::threads`, at most 64 used).
    pub build: usize,
    /// The skeleton's prepass pool.
    pub prepass: usize,
    /// The most tile workers the scheduler asked for.
    pub scheduler: usize,
}

/// Stand-in draws per frame while the index was not ready.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StandIns {
    pub frames: usize,
    pub max: usize,
    pub mean: f64,
}

/// What a run measured. Times are in milliseconds; the timeline is from the open.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Report {
    /// The script ran to its end. A run that did not says why in `error`.
    pub ok: bool,
    pub error: Option<String>,
    /// `headless` or `window`.
    pub mode: String,
    pub file: String,
    pub size: [u32; 2],
    pub pixels_per_point: f32,
    /// The canvas in physical pixels, as of the last frame.
    pub canvas: Option<[u32; 2]>,
    pub adapter: String,
    pub memory_budget: u64,
    /// The document built the index (it was not found fresh).
    pub built: bool,
    pub open_ms: Option<f64>,
    pub first_outline_ms: Option<f64>,
    pub tops_outlined_ms: Option<f64>,
    pub tops_outlined_complete_ms: Option<f64>,
    /// Cells the source listed as tops when `tops_outlined_ms` was met.
    pub tops_at_outline: usize,
    pub tops_decoded_ms: Option<f64>,
    pub first_density_ms: Option<f64>,
    pub first_complete_ms: Option<f64>,
    pub ready_ms: Option<f64>,
    pub close_ms: Option<f64>,
    /// The build phase the close was asked for in (`None`: at the end of the script).
    pub close_phase: Option<String>,
    /// With `--index`: the build's temporary files (`<index>.tmp.*`) beside the index right after
    /// the close, and how long after the close the last of them went (up to 10 s; `None` if some
    /// were still there). A build let go of at the close's deadline cleans up on its own thread,
    /// which the process keeps alive this long.
    pub temp_files_at_close: Option<usize>,
    pub temp_files_gone_ms: Option<f64>,
    /// When each build phase was first seen.
    pub phases: BTreeMap<String, f64>,
    /// The prepass when `tops_decoded_ms` was met, and the last seen.
    pub prepass_at_tops_decoded: Option<Prepass>,
    pub prepass: Option<Prepass>,
    /// Cells the source of the first complete frame listed as tops.
    pub tops: usize,
    pub frames: u64,
    /// Canvas callbacks that ran (`prepare`).
    pub callback_frames: u64,
    /// The CPU work of a frame (the first three left out), and of the frames before and after the
    /// index was in use; the first three alone.
    pub frame_ms: Stats,
    pub frame_ms_warmup: Stats,
    pub frame_ms_loading: Stats,
    pub frame_ms_ready: Stats,
    /// The canvas callback's `prepare`, and the window's run of its UI (egui's run headless).
    pub prepare_ms: Stats,
    pub ui_ms: Stats,
    /// Up to 64 frames whose CPU work passed 16.7 ms, the first ones.
    pub slow_frames: Vec<SlowFrame>,
    /// Headless: the wait for the GPU after each frame.
    pub gpu_ms: Option<Stats>,
    /// Window: the frame intervals.
    pub intervals: Option<Intervals>,
    /// Window: frames the system gave no surface to present to (an occluded window, a locked
    /// screen). eframe asks for the canvas's work before it asks for the surface and drops the
    /// frame, work and all, when there is none, so such a frame draws nothing and waits for no
    /// display: a window run with any is not a measurement of frame intervals.
    pub surface_skipped: Option<u64>,
    /// Window: of those, the ones in the first frames, while the window opens (eframe configures
    /// its surface then); they do not spoil a run, a later one does.
    pub surface_skipped_warmup: Option<u64>,
    /// Settles while the index was in use (to the view complete, and to the scheduler idle),
    /// and every settle.
    pub settle_ms: Stats,
    pub settle_idle_ms: Stats,
    pub settles: Vec<SettleRecord>,
    pub settle_by_level: Vec<LevelSettles>,
    pub stand_ins_loading: StandIns,
    pub snaps: Vec<SnapRecord>,
    pub measures: Vec<MeasureRecord>,
    /// With `--findings`: the panel's file and tree as the run left them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings: Option<FindingsRecord>,
    /// Pixels of a settled view that are not the background, per readback.
    pub nonblank_px: Vec<u64>,
    /// Scenes the scheduler made, and tiles that failed (G5).
    pub tiles: u64,
    pub failed: u64,
    pub requested: u64,
    pub cancelled: u64,
    pub skipped: u64,
    /// The most polygons that failed to tessellate over the scenes of one frame.
    pub scene_failed: u64,
    /// The most scenes that could not fit the GPU share even alone.
    pub failed_scenes: usize,
    /// Errors the device reported (at most 16 kept).
    pub renderer_errors: Vec<String>,
    pub gpu_lost: bool,
    /// The peak live heap (`--features count-heap` with `RECTILIS_COUNT_HEAP=1`).
    pub peak_live_heap: Option<u64>,
    /// Linux: the largest `RssAnon` seen.
    pub rss_anon_peak_bytes: Option<u64>,
    pub threads: Threads,
    /// With `--bench-trace`: every frame that drew something different from the frame before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<Vec<TraceRow>>,
    /// With `--record`: what the recording wrote and what it cost (`crate::record`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<RecordSummary>,
}

/// A frame whose CPU work passed 16.7 ms.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SlowFrame {
    pub at_ms: f64,
    pub cpu_ms: f64,
    pub ui_ms: f64,
    pub prepare_ms: f64,
    pub level: i8,
    /// Text labels drawn, scenes drawn and the index in use.
    pub labels: usize,
    pub exact: usize,
    pub stand_ins: usize,
    pub ready: bool,
}

/// One frame of a trace.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceRow {
    pub ms: f64,
    /// `opening`, `preview` (with the build's phase), `ready` or `failed`.
    pub state: String,
    pub generation: Option<u64>,
    pub indexed: bool,
    pub top_box: bool,
    pub exact: usize,
    pub stand_ins: usize,
    pub loading: usize,
    pub outlines: usize,
    pub coverage_blocks: usize,
    pub neutral_blocks: usize,
    pub triangles: u64,
    pub deferred: usize,
    pub not_resident: usize,
    pub level: i8,
    pub in_flight: usize,
}

// ---------------------------------------------------------------------------------------
// The driver: the script, played between frames.
// ---------------------------------------------------------------------------------------

/// What the frame before took.
#[derive(Clone, Copy, Debug)]
struct FrameSample {
    /// The frame's CPU work (see the module notes), and the window's run of the UI within it
    /// (`ViewerApp::show`, headless inside egui's run).
    cpu_ms: f64,
    ui_ms: f64,
    /// Headless: the GPU wait after it.
    gpu_ms: Option<f64>,
    /// Window: the interval since the frame before.
    interval_ms: Option<f64>,
    /// Window: the frame before was presented (the system had a surface for it).
    presented: bool,
    ended: Instant,
}

enum Active {
    Fit {
        since: Instant,
        timeout: Duration,
        asked: bool,
    },
    Zoom {
        left: u32,
        per: f64,
        at: [f32; 2],
    },
    Pan {
        left: u32,
        dx: f32,
        dy: f32,
    },
    Window {
        rect: Option<[i64; 4]>,
        fraction: Option<[f64; 4]>,
        asked: bool,
    },
    Settle {
        since: Instant,
        timeout: Duration,
        ready: bool,
        before: SchedStats,
        /// When the view was first complete, from `since`.
        shown: Option<f64>,
    },
    WaitReady {
        since: Instant,
        timeout: Duration,
    },
    Wait {
        until: Instant,
    },
    Snap {
        since: Instant,
        timeout: Duration,
        snapper: Snapper,
        level: i8,
        asked: bool,
    },
    Measure {
        since: Instant,
        timeout: Duration,
        at: Option<[i64; 2]>,
        asked: Option<Point>,
    },
    Close {
        since: Instant,
        timeout: Duration,
        phase: Option<Phase>,
    },
}

struct Driver {
    steps: Vec<Step>,
    next: usize,
    active: Option<Active>,
    start: Instant,
    timeout: Duration,
    budget: u64,
    /// The index named with `--index`, whose temporary files a close looks for.
    index: Option<PathBuf>,
    /// The last move, for the next settle's label, and what the scheduler had done when it began.
    last_move: &'static str,
    move_stats: Option<SchedStats>,
    finished: bool,
    report: Report,
    frame_cpu: Vec<f64>,
    frame_loading: Vec<f64>,
    frame_ready: Vec<f64>,
    prepare: Vec<f64>,
    ui: Vec<f64>,
    warmup: Vec<f64>,
    gpu: Vec<f64>,
    intervals: Vec<f64>,
    excluded: usize,
    exclude_next: bool,
    stand_ins: Vec<usize>,
    last_callbacks: u64,
    /// The canvas callback ran for the frame last looked at.
    callback_ran: bool,
    /// The drawn pixel nearest the middle in the last settled view read back.
    content_px: Option<[f32; 2]>,
    /// The frame last looked at was complete (every visible tile exact, nothing to upload).
    frame_complete: bool,
    /// Frames as they changed, with `--bench-trace`.
    trace: Option<Vec<TraceRow>>,
}

fn ms_between(a: Instant, b: Instant) -> f64 {
    b.saturating_duration_since(a).as_secs_f64() * 1e3
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

impl Driver {
    fn new(script: &Script, start: Instant, timeout: Duration, args: &ViewerArgs) -> Driver {
        let mut report = Report {
            memory_budget: args.budget.total,
            ..Report::default()
        };
        // As the document hands them on: the build's own pool takes `IndexOptions::threads`, of
        // which it uses at most 64 (`build.rs` MAX_WORKERS), and the prepass pool the same count
        // (`skeleton/prepass.rs`). Keep these in step with those two.
        report.threads.build = args.threads.clamp(1, 64);
        report.threads.prepass = args.threads.max(1);
        Driver {
            steps: script.expanded(),
            next: 0,
            active: None,
            start,
            timeout,
            budget: args.budget.total,
            index: args.index.clone(),
            last_move: "none",
            move_stats: None,
            finished: false,
            report,
            frame_cpu: Vec::new(),
            frame_loading: Vec::new(),
            frame_ready: Vec::new(),
            prepare: Vec::new(),
            ui: Vec::new(),
            warmup: Vec::new(),
            gpu: Vec::new(),
            intervals: Vec::new(),
            excluded: 0,
            exclude_next: false,
            stand_ins: Vec::new(),
            last_callbacks: 0,
            callback_ran: false,
            content_px: None,
            frame_complete: false,
            trace: None,
        }
    }

    fn at(&self, t: Instant) -> f64 {
        ms_between(self.start, t)
    }

    /// Ends the run with an error.
    fn fail(&mut self, app: &mut ViewerApp, message: String) {
        self.report.error = Some(message);
        self.report.ok = false;
        self.end(app);
    }

    /// Closes the document (unless a close step did) and stops.
    fn end(&mut self, app: &mut ViewerApp) {
        self.report.findings = app.findings().map(|list| FindingsRecord {
            file: list.path().display().to_string(),
            findings: list.all().len(),
            reviewed: (0..list.all().len())
                .filter(|&i| list.review(i).is_some())
                .count(),
            waived: (0..list.all().len())
                .filter(|&i| list.review(i).is_some_and(|r| r.flag == Flag::Waived))
                .count(),
            tree: list
                .tree()
                .iter()
                .map(|b| BranchRecord {
                    path: b.path.clone(),
                    under: b.under,
                    here: b.here,
                })
                .collect(),
            review_error: list.review_error().map(str::to_string),
        });
        if self.report.close_ms.is_none() {
            self.close(app);
        }
        self.finished = true;
    }

    /// Called at the start of every frame: looks at what the frame before drew, then moves the
    /// script on. False once the run is over (the document is closed by then).
    fn tick(
        &mut self,
        app: &mut ViewerApp,
        before: Option<FrameSample>,
        readback: &dyn Fn() -> Option<Readback>,
    ) -> bool {
        if self.finished {
            return false;
        }
        if let Some(sample) = before {
            self.observe(app, sample);
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.start) > self.timeout {
            self.fail(
                app,
                format!("the run passed its time limit of {:?}", self.timeout),
            );
            return false;
        }
        if let Some(DocState::Failed { message, .. }) = app.document_state() {
            let message = format!("the index could not be built: {message}");
            self.fail(app, message);
            return false;
        }
        loop {
            if self.active.is_none() {
                let Some(step) = self.steps.get(self.next).cloned() else {
                    self.report.ok = self.report.error.is_none();
                    self.end(app);
                    return false;
                };
                self.next += 1;
                self.active = Some(self.begin(app, step, before.map_or(now, |s| s.ended)));
            }
            match self.advance(app, before, readback) {
                Ok(true) => {}
                Ok(false) => return true,
                Err(message) => {
                    self.fail(app, message);
                    return false;
                }
            }
            // A close step ends the run, as the end of the script does.
            if self.finished {
                self.report.ok = self.report.error.is_none();
                return false;
            }
        }
    }

    fn begin(&mut self, app: &ViewerApp, step: Step, prev_end: Instant) -> Active {
        let now = Instant::now();
        if matches!(
            step,
            Step::Fit { .. } | Step::Zoom { .. } | Step::Pan { .. } | Step::Window { .. }
        ) {
            self.move_stats = Some(app.scheduler_stats());
        }
        match step {
            Step::Fit { timeout_s } => Active::Fit {
                since: now,
                timeout: secs(timeout_s),
                asked: false,
            },
            Step::Zoom {
                factor,
                frames,
                about,
            } => {
                self.last_move = if factor >= 1.0 { "zoom_in" } else { "zoom_out" };
                let [w, h] = app.camera().size().map(|n| n as f32);
                let at = match (about, self.content_px) {
                    (About::Content, Some(px)) => px,
                    _ => [w / 2.0, h / 2.0],
                };
                Active::Zoom {
                    left: frames,
                    per: factor.powf(1.0 / f64::from(frames)),
                    at,
                }
            }
            Step::Pan { x, y, frames } => {
                self.last_move = "pan";
                let [w, h] = app.camera().size().map(f64::from);
                let n = f64::from(frames);
                Active::Pan {
                    left: frames,
                    dx: (x * w / n) as f32,
                    dy: (y * h / n) as f32,
                }
            }
            Step::Window { rect, fraction } => {
                self.last_move = "window";
                Active::Window {
                    rect,
                    fraction,
                    asked: false,
                }
            }
            Step::Settle { timeout_s } => Active::Settle {
                since: prev_end,
                timeout: secs(timeout_s),
                ready: matches!(app.document_state(), Some(DocState::Ready)),
                before: app.scheduler_stats(),
                shown: None,
            },
            Step::WaitReady { timeout_s } => Active::WaitReady {
                since: now,
                timeout: secs(timeout_s),
            },
            Step::Wait { seconds } => Active::Wait {
                until: now + secs(seconds),
            },
            Step::Snap { timeout_s } => Active::Snap {
                since: now,
                timeout: secs(timeout_s),
                snapper: Snapper::new(),
                level: level_for_scale(app.camera().scale()),
                asked: false,
            },
            Step::Measure { at, timeout_s } => Active::Measure {
                since: now,
                timeout: secs(timeout_s),
                at,
                asked: None,
            },
            Step::Close { phase, timeout_s } => Active::Close {
                since: now,
                timeout: secs(timeout_s),
                phase: phase.as_deref().and_then(phase_named),
            },
            // `expanded` writes repeats out; one that got here waits for nothing.
            Step::Repeat { .. } => Active::Wait { until: now },
        }
    }
}

impl Driver {
    /// Takes what the scheduler counted, then closes the document and times it.
    fn close(&mut self, app: &mut ViewerApp) {
        let st = app.scheduler_stats();
        self.report.tiles = st.completed;
        self.report.failed = st.failed;
        self.report.requested = st.requested;
        self.report.cancelled = st.cancelled;
        self.report.skipped = st.skipped;
        let t = Instant::now();
        app.close();
        let closed = Instant::now();
        self.report.close_ms = Some(ms_between(t, closed));
        if let Some(index) = &self.index {
            self.report.temp_files_at_close = Some(temp_files(index));
            let mut gone = None;
            while closed.elapsed() < TEMP_WAIT {
                if temp_files(index) == 0 {
                    gone = Some(ms_between(closed, Instant::now()));
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            self.report.temp_files_gone_ms = gone;
        }
    }

    /// Moves the active step on by a frame. `Ok(true)` when it is done (it is then no longer
    /// active), `Ok(false)` when it needs another frame.
    fn advance(
        &mut self,
        app: &mut ViewerApp,
        before: Option<FrameSample>,
        readback: &dyn Fn() -> Option<Readback>,
    ) -> Result<bool, String> {
        let Some(mut active) = self.active.take() else {
            return Ok(true);
        };
        let done = self.advance_step(app, &mut active, before, readback)?;
        if !done {
            self.active = Some(active);
        }
        Ok(done)
    }

    fn advance_step(
        &mut self,
        app: &mut ViewerApp,
        active: &mut Active,
        before: Option<FrameSample>,
        readback: &dyn Fn() -> Option<Readback>,
    ) -> Result<bool, String> {
        let now = Instant::now();
        match active {
            Active::Fit {
                since,
                timeout,
                asked,
            } => {
                // A move takes the frame that draws it; the step ends once that frame is drawn.
                if *asked {
                    return Ok(true);
                }
                if app.top_bbox().is_some() {
                    app.fit_view();
                    *asked = true;
                    self.last_move = "fit";
                    return Ok(false);
                }
                if now.saturating_duration_since(*since) > *timeout {
                    return Err(format!(
                        "the top cell's box was not known within {timeout:?}"
                    ));
                }
                Ok(false)
            }
            Active::Zoom { left, per, at } => {
                if *left == 0 {
                    return Ok(true);
                }
                let mut cam = *app.camera();
                cam.zoom_about(*at, *per);
                app.set_camera(cam);
                *left -= 1;
                Ok(false)
            }
            Active::Pan { left, dx, dy } => {
                if *left == 0 {
                    return Ok(true);
                }
                let mut cam = *app.camera();
                cam.pan_px([*dx, *dy]);
                app.set_camera(cam);
                *left -= 1;
                Ok(false)
            }
            Active::Window {
                rect,
                fraction,
                asked,
            } => {
                if *asked {
                    return Ok(true);
                }
                let target = match (*rect, *fraction) {
                    (Some([x0, y0, x1, y1]), _) => Rect {
                        min: Point::new(x0, y0),
                        max: Point::new(x1, y1),
                    },
                    (None, Some([fx0, fy0, fx1, fy1])) => {
                        let b = app
                            .top_bbox()
                            .ok_or("a window by fraction needs the top cell's box")?;
                        let w = (b.max.x - b.min.x) as f64;
                        let h = (b.max.y - b.min.y) as f64;
                        let x = |f: f64| b.min.x.saturating_add((w * f).round() as i64);
                        let y = |f: f64| b.min.y.saturating_add((h * f).round() as i64);
                        Rect {
                            min: Point::new(x(fx0), y(fy0)),
                            max: Point::new(x(fx1), y(fy1)),
                        }
                    }
                    (None, None) => return Err("a window with no box".to_string()),
                };
                let mut cam = *app.camera();
                cam.fit(target, 0.0);
                app.set_camera(cam);
                *asked = true;
                Ok(false)
            }
            Active::Settle {
                since,
                timeout,
                ready,
                before: stats_before,
                shown,
            } => {
                let end = before.map_or(now, |s| s.ended);
                if shown.is_none() && self.frame_complete {
                    *shown = Some(ms_between(*since, end));
                }
                let settled = app.settled() && self.callback_ran;
                let waited = now.saturating_duration_since(*since);
                if !settled && waited <= *timeout {
                    return Ok(false);
                }
                let timeout_ms = timeout.as_secs_f64() * 1e3;
                let st = app.scheduler_stats();
                let stats_before = self
                    .move_stats
                    .take()
                    .unwrap_or_else(|| stats_before.clone());
                let sum = app.frame_summary();
                self.report.settles.push(SettleRecord {
                    label: self.last_move.to_string(),
                    level: level_for_scale(app.camera().scale()),
                    ms: shown.unwrap_or(timeout_ms),
                    timed_out: shown.is_none(),
                    idle_ms: if settled {
                        ms_between(*since, end)
                    } else {
                        timeout_ms
                    },
                    idle_timed_out: !settled,
                    ready: *ready,
                    requested: st.requested.saturating_sub(stats_before.requested),
                    completed: st.completed.saturating_sub(stats_before.completed),
                    exact: sum.exact,
                    stand_ins: sum.stand_ins,
                    query_ms: st.latency_ms,
                    workers: app.scheduler_workers(),
                });
                self.last_move = "none";
                if settled {
                    let r = readback();
                    self.report.nonblank_px.push(r.map_or(0, |r| r.nonblank));
                    self.content_px = r.and_then(|r| r.nearest);
                    self.exclude_next = true;
                }
                Ok(true)
            }
            Active::WaitReady { since, timeout } => {
                if matches!(app.document_state(), Some(DocState::Ready)) {
                    return Ok(true);
                }
                if now.saturating_duration_since(*since) > *timeout {
                    return Err(format!("the index was not in use within {timeout:?}"));
                }
                Ok(false)
            }
            Active::Wait { until } => Ok(now >= *until),
            Active::Snap {
                since,
                timeout,
                snapper,
                level,
                asked,
            } => {
                if !*asked {
                    let (Some(src), Some(shape)) = (app.source().cloned(), app.shape()) else {
                        return Err("a snap needs a source to snap to".to_string());
                    };
                    let sizing = src
                        .sizing(shape.top, self.budget)
                        .map_err(|e| format!("the snap query cannot be sized: {e}"))?;
                    let cam = *app.camera();
                    let [w, h] = cam.size().map(|n| n as f32);
                    let req = SnapRequest {
                        pointer: cam.screen_to_world([w / 2.0, h / 2.0]),
                        radius: SNAP_PX * cam.scale(),
                        top: shape.top,
                        depth: shape.depth,
                        visible: None,
                        hidden: None,
                        generation: src.generation(),
                    };
                    *since = now;
                    *level = level_for_scale(cam.scale());
                    snapper.want(Some(req), Some(&src), &sizing);
                    *asked = true;
                    return Ok(false);
                }
                let stats = snapper.stats();
                let answered = snapper.snapped().is_some();
                let timed_out = now.saturating_duration_since(*since) > *timeout;
                if !(answered || stats.failed > 0 || timed_out) {
                    return Ok(false);
                }
                self.report.snaps.push(SnapRecord {
                    level: *level,
                    ms: ms_between(*since, now),
                    answered,
                    timed_out: !answered && timed_out,
                    truncated: stats.truncated > 0,
                });
                snapper.release(Duration::from_secs(2));
                // Letting go of the search can take a while; that frame is the bench's.
                self.exclude_next = true;
                Ok(true)
            }
            Active::Measure {
                since,
                timeout,
                at,
                asked,
            } => {
                let Some(point) = *asked else {
                    if app.source().is_none() {
                        return Err("a measure needs a source to measure".to_string());
                    }
                    let cam = *app.camera();
                    let [w, h] = cam.size().map(|n| n as f32);
                    let point = at.map_or_else(
                        || cam.screen_to_world([w / 2.0, h / 2.0]),
                        |[x, y]| Point::new(x, y),
                    );
                    *since = now;
                    app.measure_at(point);
                    *asked = Some(point);
                    return Ok(false);
                };
                let timed_out = now.saturating_duration_since(*since) > *timeout;
                if app.measuring_width() && !timed_out {
                    return Ok(false);
                }
                let answer = app.measured().filter(|a| a.at == point);
                let edge = |[a, b]: [Point; 2]| [[a.x, a.y], [b.x, b.y]];
                let metres = app.source().map_or(f64::NAN, DataSource::meters_per_dbu);
                self.report.measures.push(MeasureRecord {
                    at: [point.x, point.y],
                    ms: ms_between(*since, now),
                    timed_out: app.measuring_width(),
                    error: app.measure_error().map(str::to_string),
                    pairs: answer.map_or_else(Vec::new, |a| {
                        a.measured
                            .pairs
                            .iter()
                            .map(|p| PairRecord {
                                kind: match p.kind {
                                    PairKind::Width => "width",
                                    PairKind::Gap => "gap",
                                },
                                layer: p.layer.layer,
                                datatype: p.layer.datatype,
                                distance: p.distance,
                                distance_um: units::um_text(p.distance as f64, metres),
                                first: edge(p.first),
                                second: edge(p.second),
                            })
                            .collect()
                    }),
                    unmeasured: answer.map_or_else(Vec::new, |a| {
                        a.measured
                            .unmeasured
                            .iter()
                            .map(|(k, why)| UnmeasuredRecord {
                                layer: k.layer,
                                datatype: k.datatype,
                                why: match why {
                                    Unmeasured::OffAxis => "off_axis",
                                    Unmeasured::BeyondReach => "beyond_reach",
                                },
                            })
                            .collect()
                    }),
                });
                Ok(true)
            }
            Active::Close {
                since,
                timeout,
                phase,
            } => {
                let reached = match (*phase, app.document_state()) {
                    (None, _) => true,
                    (Some(p), Some(DocState::Preview(st))) => match st.phase {
                        Some(now_in) if now_in == p => true,
                        Some(now_in) if rank(now_in) > rank(p) => {
                            return Err(format!(
                                "the build passed the {} phase before a frame saw it",
                                phase_name(p)
                            ));
                        }
                        _ => false,
                    },
                    (Some(p), Some(DocState::Ready)) => {
                        return Err(format!(
                            "the build ended before the {} phase was seen",
                            phase_name(p)
                        ));
                    }
                    _ => false,
                };
                if reached {
                    self.report.close_phase = phase.map(|p| phase_name(p).to_string());
                    self.close(app);
                    self.finished = true;
                    return Ok(true);
                }
                if now.saturating_duration_since(*since) > *timeout {
                    return Err(format!(
                        "the build did not reach the phase within {timeout:?}"
                    ));
                }
                Ok(false)
            }
        }
    }

    /// Looks at what the frame before drew.
    fn observe(&mut self, app: &ViewerApp, sample: FrameSample) {
        self.report.frames += 1;
        let at = self.at(sample.ended);
        let canvas = app.report();
        let sum = app.frame_summary();
        self.callback_ran = canvas.frames > self.last_callbacks;
        self.last_callbacks = canvas.frames;
        self.report.callback_frames = canvas.frames;
        if self.callback_ran {
            self.prepare.push(canvas.prepare_ms);
        }
        // The first frames make the pipelines, the font atlas and the first uploads; they are
        // counted apart (`frame_ms_warmup`), not in `frame_ms`.
        if self.report.frames <= WARM_FRAMES {
            self.warmup.push(sample.cpu_ms);
        } else {
            self.frame_cpu.push(sample.cpu_ms);
        }
        self.ui.push(sample.ui_ms);
        if let Some(g) = sample.gpu_ms {
            self.gpu.push(g);
        }
        if let Some(iv) = sample.interval_ms {
            if self.report.frames <= WARM_FRAMES || self.exclude_next || !sample.presented {
                self.excluded += 1;
            } else {
                self.intervals.push(iv);
            }
        }
        self.exclude_next = false;

        let state = app.document_state().cloned();
        let ready = matches!(state, Some(DocState::Ready));
        if sample.cpu_ms > 16.7 && self.report.slow_frames.len() < 64 {
            self.report.slow_frames.push(SlowFrame {
                at_ms: at,
                cpu_ms: sample.cpu_ms,
                ui_ms: sample.ui_ms,
                prepare_ms: if self.callback_ran {
                    canvas.prepare_ms
                } else {
                    0.0
                },
                level: level_for_scale(app.camera().scale()),
                labels: app.labels().len(),
                exact: sum.exact,
                stand_ins: sum.stand_ins,
                ready,
            });
        }
        if ready {
            self.report.ready_ms.get_or_insert(at);
            self.frame_ready.push(sample.cpu_ms);
        } else {
            self.frame_loading.push(sample.cpu_ms);
            if sum.generation.is_some() {
                self.stand_ins.push(sum.stand_ins);
            }
        }
        if let Some(DocState::Preview(st)) = &state {
            // A fresh index goes from opening straight to ready; a preview means a build.
            self.report.built = true;
            if let Some(p) = st.phase {
                self.report
                    .phases
                    .entry(phase_name(p).to_string())
                    .or_insert(at);
            }
            if let Some(pp) = st.prepass {
                self.report.prepass = Some(Prepass {
                    decoded: pp.decoded,
                    skipped: pp.skipped,
                    total: pp.total,
                    bytes: pp.bytes,
                });
            }
        }
        if app.source().is_some() {
            self.report.open_ms.get_or_insert(at);
        }
        if let Some([_, _, w, h]) = app.canvas_pixels() {
            self.report.canvas = Some([w, h]);
        }
        if sum.outlines > 0 {
            self.report.first_outline_ms.get_or_insert(at);
        }
        if sum.coverage_blocks > 0 {
            self.report.first_density_ms.get_or_insert(at);
        }
        let f = canvas.last_frame;
        let complete = self.callback_ran
            && sum.generation.is_some()
            && sum.loading == 0
            && f.deferred == 0
            && f.not_resident == 0
            && f.no_layers == 0;
        self.frame_complete = complete;
        if self.report.tops_outlined_ms.is_none()
            && self.callback_ran
            && sum.outlines > 0
            && let (Some(src), Some(shape)) = (app.source(), app.shape())
            && src.cell_bbox(shape.top).is_some()
        {
            self.report.tops_outlined_ms = Some(at);
            self.report.tops_at_outline = src.top_cells().len();
        }
        if complete && let (Some(src), Some(shape)) = (app.source(), app.shape()) {
            let top = shape.top;
            if self.report.tops_outlined_complete_ms.is_none() && src.cell_bbox(top).is_some() {
                self.report.tops_outlined_complete_ms = Some(at);
            }
            if self.report.tops_decoded_ms.is_none()
                && src.is_decoded(top)
                && src
                    .children(top)
                    .iter()
                    .all(|&(c, _)| src.cell_bbox(c).is_some())
            {
                self.report.tops_decoded_ms = Some(at);
                self.report.prepass_at_tops_decoded = self.report.prepass;
            }
            if self.report.first_complete_ms.is_none() && sum.indexed && app.settled() {
                self.report.first_complete_ms = Some(at);
                self.report.tops = src.top_cells().len();
            }
        }

        if let Some(trace) = self.trace.as_mut() {
            let state = match &state {
                None | Some(DocState::Opening) => "opening".to_string(),
                Some(DocState::Preview(st)) => {
                    format!("preview {}", st.phase.map_or("-", phase_name))
                }
                Some(DocState::Ready) => "ready".to_string(),
                Some(DocState::Failed { .. }) => "failed".to_string(),
            };
            let row = TraceRow {
                ms: at,
                state,
                generation: sum.generation,
                indexed: sum.indexed,
                top_box: app.top_bbox().is_some(),
                exact: sum.exact,
                stand_ins: sum.stand_ins,
                loading: sum.loading,
                outlines: sum.outlines,
                coverage_blocks: sum.coverage_blocks,
                neutral_blocks: sum.neutral_blocks,
                triangles: sum.triangles,
                deferred: f.deferred,
                not_resident: f.not_resident,
                level: level_for_scale(app.camera().scale()),
                in_flight: app.scheduler_stats().in_flight,
            };
            let same = trace.last().is_some_and(|last: &TraceRow| {
                TraceRow {
                    ms: last.ms,
                    in_flight: last.in_flight,
                    ..row.clone()
                } == *last
            });
            if !same {
                trace.push(row);
            }
        }
        for e in app.error_sink().errors() {
            if self.report.renderer_errors.len() < 16 && !self.report.renderer_errors.contains(&e) {
                self.report.renderer_errors.push(e);
            }
        }
        self.report.gpu_lost |= app.gpu_lost();
        self.report.failed_scenes = self.report.failed_scenes.max(canvas.failed_scenes);
        self.report.scene_failed = self.report.scene_failed.max(sum.scene_failed);
        self.report.threads.scheduler = self.report.threads.scheduler.max(app.scheduler_workers());
        if self.report.frames % 30 == 1
            && let Some(anon) = rss_anon_bytes()
        {
            let peak = self.report.rss_anon_peak_bytes.get_or_insert(0);
            *peak = (*peak).max(anon);
        }
    }

    /// The report, with the figures worked out.
    fn finish(
        &mut self,
        mode: &str,
        file: &Path,
        size: [u32; 2],
        ppp: f32,
        adapter: String,
    ) -> Report {
        let mut r = std::mem::take(&mut self.report);
        r.mode = mode.to_string();
        r.file = file.display().to_string();
        r.size = size;
        r.pixels_per_point = ppp;
        r.adapter = adapter;
        r.frame_ms = Stats::of(&self.frame_cpu);
        r.frame_ms_warmup = Stats::of(&self.warmup);
        r.frame_ms_loading = Stats::of(&self.frame_loading);
        r.frame_ms_ready = Stats::of(&self.frame_ready);
        r.prepare_ms = Stats::of(&self.prepare);
        r.ui_ms = Stats::of(&self.ui);
        r.gpu_ms = (!self.gpu.is_empty()).then(|| Stats::of(&self.gpu));
        if mode == "window" {
            let over = self
                .intervals
                .iter()
                .filter(|&&v| v > SLOW_INTERVAL_MS)
                .count();
            r.intervals = Some(Intervals {
                ms: Stats::of(&self.intervals),
                over_25ms: over,
                share_over_25ms: if self.intervals.is_empty() {
                    0.0
                } else {
                    over as f64 / self.intervals.len() as f64
                },
                excluded: self.excluded,
            });
        }
        let ready: Vec<&SettleRecord> = r.settles.iter().filter(|s| s.ready).collect();
        r.settle_ms = Stats::of(&ready.iter().map(|s| s.ms).collect::<Vec<_>>());
        r.settle_idle_ms = Stats::of(&ready.iter().map(|s| s.idle_ms).collect::<Vec<_>>());
        let mut by_level: BTreeMap<i8, (Vec<f64>, Vec<f64>, usize)> = BTreeMap::new();
        for s in ready {
            let e = by_level.entry(s.level).or_default();
            e.0.push(s.ms);
            e.1.push(s.idle_ms);
            e.2 += usize::from(s.timed_out);
        }
        r.settle_by_level = by_level
            .into_iter()
            .map(|(level, (ms, idle, timed_out))| LevelSettles {
                level,
                ms: Stats::of(&ms),
                timed_out,
                idle_ms: Stats::of(&idle),
            })
            .collect();
        r.stand_ins_loading = StandIns {
            frames: self.stand_ins.len(),
            max: self.stand_ins.iter().copied().max().unwrap_or(0),
            mean: if self.stand_ins.is_empty() {
                0.0
            } else {
                self.stand_ins.iter().sum::<usize>() as f64 / self.stand_ins.len() as f64
            },
        };
        r.peak_live_heap = peak_live_heap();
        r.trace = self.trace.take();
        r
    }
}

/// How long a close waits for the build's temporary files to go.
const TEMP_WAIT: Duration = Duration::from_secs(10);

/// The build's temporary files and work directories beside `index` (`<index>.tmp.*`).
fn temp_files(index: &Path) -> usize {
    let (Some(dir), Some(name)) = (index.parent(), index.file_name()) else {
        return 0;
    };
    let prefix = format!("{}.tmp.", name.to_string_lossy());
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .count()
    })
}

/// The order of the build's phases.
fn rank(p: Phase) -> u8 {
    match p {
        Phase::Probe => 0,
        Phase::Scan => 1,
        Phase::Hierarchy => 2,
        Phase::Instances => 3,
        Phase::Tiles => 4,
        Phase::Publish => 5,
    }
}

fn peak_live_heap() -> Option<u64> {
    #[cfg(feature = "count-heap")]
    {
        rectilis_heap::peak_bytes()
    }
    #[cfg(not(feature = "count-heap"))]
    {
        None
    }
}

/// Linux: the process's anonymous resident memory now (`RssAnon`).
fn rss_anon_bytes() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("RssAnon:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

/// What a readback of a settled view found.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Readback {
    /// Pixels that are not the background.
    nonblank: u64,
    /// The centre of the drawn pixel nearest the middle of the canvas.
    nearest: Option<[f32; 2]>,
}

/// The canvas's last resolved frame, read back; `None` when there is no frame to read.
fn read_back(rs: &RenderState) -> Option<Readback> {
    let renderer = rs.renderer.read();
    let res = renderer.callback_resources.get::<CanvasResources>()?;
    let texture = res.renderer.resolved()?;
    let size = res.renderer.target_size()?;
    let bytes = read_rgba(&rs.device, &rs.queue, texture, size).ok()?;
    let [w, h] = size.map(i64::from);
    let mut nonblank = 0u64;
    let mut nearest: Option<(i64, [f32; 2])> = None;
    for (i, p) in bytes.as_chunks::<4>().0.iter().enumerate() {
        if p[..3] == BACKGROUND {
            continue;
        }
        nonblank += 1;
        let i = i as i64;
        let (x, y) = (i % w, i / w);
        let d = (2 * x + 1 - w).pow(2) + (2 * y + 1 - h).pow(2);
        if nearest.is_none_or(|(best, _)| d < best) {
            nearest = Some((d, [x as f32 + 0.5, y as f32 + 0.5]));
        }
    }
    Some(Readback {
        nonblank,
        nearest: nearest.map(|(_, px)| px),
    })
}

// ---------------------------------------------------------------------------------------
// The runs.
// ---------------------------------------------------------------------------------------

/// What a run is given.
#[derive(Clone, Debug)]
pub struct BenchOptions {
    pub script: Script,
    pub file: PathBuf,
    /// The window, in points (headless: one point is one pixel).
    pub size: [u32; 2],
    /// The whole run's limit; past it the run ends with an error.
    pub timeout: Duration,
    /// Keep a trace of the frames in the report.
    pub trace: bool,
    /// Headless: record every frame that changed as a PNG into this folder, with a manifest
    /// (`crate::record`). The folder must be new or empty ([`crate::record::prepare_dir`]).
    pub record: Option<PathBuf>,
    pub viewer: ViewerArgs,
}

/// Why a run gave no report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    /// There is no GPU adapter to draw with.
    NoAdapter(String),
    /// The window could not be opened.
    Window(String),
    /// The recording could not be started.
    Record(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::NoAdapter(e) => write!(f, "no GPU adapter: {e}"),
            RunError::Window(e) => write!(f, "could not open the window: {e}"),
            RunError::Record(e) => write!(f, "cannot record: {e}"),
        }
    }
}

/// Ends the process if a run is still going `limit` after it started, so that a run that stops
/// drawing frames (a window the system no longer redraws) cannot be left behind.
/// Before it ends the process it deletes the temporary files this process's build made beside
/// `index` (`<index>.tmp.<host>.<pid>.*`), which a build cleans up itself only when it ends.
fn watchdog(limit: Duration, index: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("rectilis-bench-watchdog".to_string())
        .spawn(move || {
            std::thread::sleep(limit + Duration::from_secs(300));
            eprintln!("rectilis-view: the benchmark is still running past its limit; stopping");
            remove_own_temp_files(&index);
            let code = rectilis_index::ErrorCode::Cancelled.class().exit_code();
            std::process::exit(i32::from(code));
        });
}

/// Deletes `<index>.tmp.*` entries whose name carries this process's id.
fn remove_own_temp_files(index: &Path) {
    let (Some(dir), Some(name)) = (index.parent(), index.file_name()) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let prefix = format!("{}.tmp.", name.to_string_lossy());
    let pid = format!(".{}.", std::process::id());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(Result::ok) {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with(&prefix) && n.contains(&pid) {
            let path = e.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
        }
    }
}

/// The index a run's document builds, if it builds one: `--index`, else its file in
/// `$RECTILIS_INDEX_DIR`, else the file's own.
fn index_of(opts: &BenchOptions) -> PathBuf {
    rectilis_index::store::named_index_path(&opts.file, opts.viewer.index.as_deref())
        .ok()
        .flatten()
        .unwrap_or_else(|| rectilis_index::store::sidecar_path(&opts.file))
}

/// A device for headless drawing, with egui's renderer on it. The instance flags come from the
/// environment for the same reason as in `gpu::test_device`: a headless benchmark measures the
/// renderer that a browser would run, so `WGPU_STRICT_WEBGPU_COMPLIANCE=1` must reach it too.
fn headless_state() -> Result<RenderState, String> {
    let backends = wgpu::Backends::from_env().unwrap_or_else(wgpu::Backends::all);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::from_env_or_default(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|e| e.to_string())?;
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rectilis bench"),
        ..Default::default()
    }))
    .map_err(|e| e.to_string())?;
    let config = egui_wgpu::WgpuConfiguration {
        wgpu_setup: egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting {
            instance: instance.clone(),
            adapter,
            device,
            queue,
        }),
        ..Default::default()
    };
    block_on(RenderState::create(
        &config,
        &instance,
        None,
        egui_wgpu::RendererOptions {
            msaa_samples: EGUI_SAMPLES,
            ..Default::default()
        },
    ))
    .map_err(|e| e.to_string())
}

/// Runs the script on the window offscreen, at 60 frames a second, one point to a pixel.
pub fn run_headless(opts: &BenchOptions) -> Result<Report, RunError> {
    watchdog(opts.timeout, index_of(opts));
    let rs = headless_state().map_err(RunError::NoAdapter)?;
    let adapter = rs.adapter.get_info().name;
    let [w, h] = opts.size;
    let ppp = 1.0;
    let target = rs.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rectilis bench window"),
        size: wgpu::Extent3d {
            width: w.max(1),
            height: h.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: rs.target_format,
        // The recorder reads the window back; without it the target is never copied.
        usage: if opts.record.is_some() {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        },
        view_formats: &[],
    });
    let mut recorder = match &opts.record {
        Some(dir) => Some(Recorder::new(dir, [w, h], rs.target_format).map_err(RunError::Record)?),
        None => None,
    };
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let screen = ScreenDescriptor {
        size_in_pixels: [w, h],
        pixels_per_point: ppp,
    };
    let ctx = egui::Context::default();
    let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32));

    let start = Instant::now();
    let mut app = ViewerApp::with_render_state(opts.viewer.clone(), &rs);
    let mut driver = Driver::new(&opts.script, start, opts.timeout, &opts.viewer);
    if opts.trace {
        driver.trace = Some(Vec::new());
    }
    let readback = || read_back(&rs);
    let mut before = None;
    loop {
        let frame_start = Instant::now();
        if !driver.tick(&mut app, before, &readback) {
            break;
        }
        let cpu_start = Instant::now();
        let mut input = egui::RawInput {
            screen_rect: Some(screen_rect),
            time: Some(start.elapsed().as_secs_f64()),
            predicted_dt: FRAME.as_secs_f32(),
            ..Default::default()
        };
        if let Some(v) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
            v.native_pixels_per_point = Some(ppp);
        }
        let mut output = ctx.run_ui(input, |ui| app.show(ui));
        let ui_ms = cpu_start.elapsed().as_secs_f64() * 1e3;
        {
            let mut renderer = rs.renderer.write();
            for (id, images) in &output.textures_delta.set {
                for image in images {
                    renderer.update_texture(&rs.device, &rs.queue, *id, image);
                }
            }
            let jobs = ctx.tessellate(output.shapes, ctx.pixels_per_point());
            let mut encoder = rs
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rectilis bench frame"),
                });
            let user = renderer.update_buffers(&rs.device, &rs.queue, &mut encoder, &jobs, &screen);
            {
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("rectilis bench egui"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                store: wgpu::StoreOp::Store,
                            },
                            depth_slice: None,
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();
                renderer.render(&mut pass, &jobs, &screen);
            }
            rs.queue
                .submit(user.into_iter().chain(std::iter::once(encoder.finish())));
            for id in &output.textures_delta.free {
                renderer.free_texture(id);
            }
            // Applied above; epaint asserts that a delta is never dropped unapplied.
            output.textures_delta.clear();
        }
        let cpu_ms = cpu_start.elapsed().as_secs_f64() * 1e3;
        let gpu_start = Instant::now();
        let _ = rs.device.poll(wgpu::PollType::wait_indefinitely());
        let ended = Instant::now();
        before = Some(FrameSample {
            cpu_ms,
            ui_ms,
            gpu_ms: Some(ms_between(gpu_start, ended)),
            interval_ms: None,
            presented: true,
            ended,
        });
        // After the frame's timings are taken, so `frame_ms` and `gpu_ms` leave it out; see
        // `crate::record` for what it does to the clock.
        if let Some(rec) = recorder.as_mut() {
            rec.frame(ms_between(start, ended), || {
                read_rgba(&rs.device, &rs.queue, &target, [w, h])
            });
        }
        if let Some(rest) = FRAME.checked_sub(frame_start.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    let mut report = driver.finish("headless", &opts.file, opts.size, ppp, adapter);
    if let Some(rec) = recorder {
        report.record = Some(rec.finish());
    }
    Ok(report)
}

/// The window of a windowed run.
struct BenchWindow {
    app: ViewerApp,
    driver: Driver,
    rs: RenderState,
    out: Arc<Mutex<Option<Report>>>,
    file: PathBuf,
    size: [u32; 2],
    /// The window's own work in the last frame, in milliseconds.
    ui_ms: f64,
    /// Frames eframe dropped for want of a surface, so far and as of the frame before, and those of
    /// them in the first frames.
    skipped: Arc<AtomicU64>,
    skipped_seen: u64,
    skipped_warmup: u64,
    drawn: bool,
    focused: bool,
    closing: bool,
}

impl BenchWindow {
    fn finish(&mut self, ppp: f32) {
        let adapter = self.rs.adapter.get_info().name;
        let mut report = self
            .driver
            .finish("window", &self.file, self.size, ppp, adapter);
        let skipped = self.skipped.load(Ordering::Relaxed);
        report.surface_skipped = Some(skipped);
        report.surface_skipped_warmup = Some(self.skipped_warmup);
        // A window that was not presented, or whose intervals were all left out, measured no frame
        // interval: the run is not a measurement, whatever else it recorded.
        let late = skipped.saturating_sub(self.skipped_warmup);
        let counted = report.intervals.as_ref().map_or(0, |i| i.ms.count);
        if report.ok && (late > 0 || counted == 0) {
            report.ok = false;
            report.error = Some(format!(
                "the window had no surface for {late} frames after it opened and {counted} frame \
                 intervals were counted: its frame intervals are not a measurement"
            ));
        }
        *self.out.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
    }
}

impl eframe::App for BenchWindow {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if !self.focused {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.focused = true;
        }
        let dt = ctx.input(|i| i.unstable_dt);
        let skipped = self.skipped.load(Ordering::Relaxed);
        let presented = skipped == self.skipped_seen;
        if self.driver.report.frames < WARM_FRAMES {
            self.skipped_warmup += skipped - self.skipped_seen;
        }
        self.skipped_seen = skipped;
        let before = self.drawn.then(|| FrameSample {
            cpu_ms: self.ui_ms + self.app.report().prepare_ms,
            ui_ms: self.ui_ms,
            gpu_ms: None,
            interval_ms: Some(f64::from(dt) * 1e3),
            presented,
            ended: Instant::now(),
        });
        let rs = self.rs.clone();
        let readback = move || read_back(&rs);
        if !self.driver.tick(&mut self.app, before, &readback) {
            self.finish(ctx.pixels_per_point());
            self.closing = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let started = Instant::now();
        self.app.show(ui);
        self.ui_ms = started.elapsed().as_secs_f64() * 1e3;
        self.drawn = true;
        ctx.request_repaint();
    }

    fn on_exit(&mut self) {
        if !self.closing {
            self.driver.fail(
                &mut self.app,
                "the window was closed before the script ended".to_string(),
            );
            self.finish(0.0);
            self.closing = true;
        }
    }
}

/// Runs the script in a real window of `opts.size` points, which closes itself at the end.
pub fn run_window(opts: &BenchOptions) -> Result<Report, RunError> {
    watchdog(opts.timeout, index_of(opts));
    let out: Arc<Mutex<Option<Report>>> = Arc::new(Mutex::new(None));
    let skipped = Arc::new(AtomicU64::new(0));
    let counter = skipped.clone();
    // eframe's own handling of each surface status, with every frame it drops counted.
    let on_surface_status = Arc::new(move |status: &wgpu::CurrentSurfaceTexture| {
        counter.fetch_add(1, Ordering::Relaxed);
        match status {
            wgpu::CurrentSurfaceTexture::Outdated => egui_wgpu::SurfaceErrorAction::Reconfigure,
            wgpu::CurrentSurfaceTexture::Lost => egui_wgpu::SurfaceErrorAction::RecreateSurface,
            _ => egui_wgpu::SurfaceErrorAction::SkipFrame,
        }
    });
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        multisampling: 0,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            on_surface_status,
            ..Default::default()
        },
        viewport: egui::ViewportBuilder::default()
            .with_title("rectilis-view benchmark")
            .with_inner_size([opts.size[0] as f32, opts.size[1] as f32])
            .with_active(true),
        ..Default::default()
    };
    let (viewer, script, timeout, trace) = (
        opts.viewer.clone(),
        opts.script.clone(),
        opts.timeout,
        opts.trace,
    );
    let (file, size, sink) = (opts.file.clone(), opts.size, out.clone());
    eframe::run_native(
        "rectilis-view-bench",
        options,
        Box::new(move |cc| {
            let rs = cc
                .wgpu_render_state
                .clone()
                .ok_or("the window has no wgpu renderer")?;
            let start = Instant::now();
            let app = ViewerApp::with_render_state(viewer.clone(), &rs);
            let mut driver = Driver::new(&script, start, timeout, &viewer);
            if trace {
                driver.trace = Some(Vec::new());
            }
            Ok(Box::new(BenchWindow {
                app,
                driver,
                rs,
                out: sink,
                file,
                size,
                ui_ms: 0.0,
                skipped,
                skipped_seen: 0,
                skipped_warmup: 0,
                drawn: false,
                focused: false,
                closing: false,
            }) as Box<dyn eframe::App>)
        }),
    )
    .map_err(|e| RunError::Window(e.to_string()))?;
    let report = out.lock().unwrap_or_else(PoisonError::into_inner).take();
    report.ok_or_else(|| RunError::Window("the window ended without a report".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watchdog_deletes_only_this_process_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("f.oas.rctidx");
        let pid = std::process::id();
        let mine_file = dir.path().join(format!("f.oas.rctidx.tmp.host.{pid}.7"));
        let mine_dir = dir
            .path()
            .join(format!("f.oas.rctidx.tmp.host.{pid}.7.work"));
        let other = dir
            .path()
            .join(format!("f.oas.rctidx.tmp.host.{}.7", pid + 1));
        let unrelated = dir.path().join(format!("g.oas.rctidx.tmp.host.{pid}.7"));
        std::fs::write(&mine_file, b"x").unwrap();
        std::fs::create_dir(&mine_dir).unwrap();
        std::fs::write(mine_dir.join("part"), b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        std::fs::write(&unrelated, b"x").unwrap();
        std::fs::write(&index, b"x").unwrap();
        remove_own_temp_files(&index);
        assert!(!mine_file.exists() && !mine_dir.exists());
        assert!(other.exists() && unrelated.exists() && index.exists());
    }
}
