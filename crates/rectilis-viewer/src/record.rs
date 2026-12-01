// SPDX-License-Identifier: MIT OR Apache-2.0
//! Recording a headless benchmark run (`rectilis-view --bench SCRIPT --record DIR`): every frame
//! the window drew that differs from the one before it, read back from the offscreen target and
//! written as a PNG into `DIR`, with a manifest (`DIR/frames.json`) that gives each picture the
//! frame it was and the time it was drawn, so the run can be played back at the speed it ran.
//!
//! The readback is done after a frame's timings are taken (`frame_ms`, `gpu_ms`) and the PNGs are
//! encoded on threads of their own, so the per-frame figures do not include it. What it does
//! change is the wall clock: the readback is taken out of the frame's 1/60 s, and a frame whose
//! work and readback pass that runs late, so a move over N frames can take longer than N/60 s, and
//! settles (timed by the clock) include the readbacks of the frames they span. The encoders also
//! compete with the tile workers for the CPU. The cost is reported (`record` in the report:
//! `readback_ms`, and `wait_ms`, the time a frame waited for an encoder to take its picture).
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use serde::Serialize;
use xxhash_rust::xxh3::xxh3_64;

use crate::bench::Stats;

/// The manifest's file name in the recording's folder.
pub const MANIFEST: &str = "frames.json";

/// Pictures read back and waiting for an encoder; a frame that finds the queue full waits.
const QUEUE: usize = 24;

/// Threads encoding PNGs.
const ENCODERS: usize = 3;

/// One picture of the recording.
#[derive(Clone, Debug, Serialize)]
pub struct RecordedFrame {
    /// The picture's file in the recording's folder.
    pub file: String,
    /// The frame of the run it is, counting from 0 (frames that drew the same picture as the one
    /// before are not written, so the numbers have gaps).
    pub frame: u64,
    /// When the frame was drawn: the end of its GPU work, in milliseconds from the open, the clock
    /// of the report's timeline.
    pub ms: f64,
}

/// The manifest, `frames.json`.
#[derive(Clone, Debug, Serialize)]
pub struct Manifest {
    /// The pictures' size in pixels.
    pub size: [u32; 2],
    /// Frames drawn in all, written or not.
    pub frames_drawn: u64,
    /// The pictures, in the order drawn.
    pub frames: Vec<RecordedFrame>,
}

/// What recording cost, in the report.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RecordSummary {
    /// The recording's folder.
    pub dir: String,
    /// Frames drawn in all.
    pub frames_drawn: u64,
    /// Pictures written: the frames that drew something different from the frame before.
    pub frames_written: usize,
    /// Reading each frame back from the GPU (outside `frame_ms` and `gpu_ms`).
    pub readback_ms: Stats,
    /// Waiting for an encoder to take a picture (the queue full).
    pub wait_ms: Stats,
    /// Why the recording is not whole, when it is not.
    pub error: Option<String>,
}

/// A picture to encode.
struct Job {
    path: PathBuf,
    rgba: Vec<u8>,
}

/// The recorder of one run.
pub struct Recorder {
    dir: PathBuf,
    size: [u32; 2],
    /// The texture's bytes are BGRA and are swapped to RGBA before encoding.
    bgra: bool,
    last: Option<u64>,
    drawn: u64,
    frames: Vec<RecordedFrame>,
    readback_ms: Vec<f64>,
    wait_ms: Vec<f64>,
    error: Option<String>,
    tx: Option<SyncSender<Job>>,
    workers: Vec<JoinHandle<Result<(), String>>>,
}

/// Refuses a folder that cannot hold a recording: one that is a file, or that already holds
/// something (pictures of two runs would mix). A missing folder is made.
pub fn prepare_dir(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        if !dir.is_dir() {
            return Err(format!("{} is not a folder", dir.display()));
        }
        let mut entries =
            fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "{} is not empty; give --record an empty or new folder",
                dir.display()
            ));
        }
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))
}

impl Recorder {
    /// A recorder writing into `dir` (made ready by [`prepare_dir`]) pictures of `size` pixels in
    /// `format`, which must be an 8-bit RGBA or BGRA format.
    pub fn new(dir: &Path, size: [u32; 2], format: wgpu::TextureFormat) -> Result<Self, String> {
        use wgpu::TextureFormat as F;
        let bgra = match format {
            F::Rgba8Unorm | F::Rgba8UnormSrgb => false,
            F::Bgra8Unorm | F::Bgra8UnormSrgb => true,
            other => return Err(format!("cannot record a target in {other:?}")),
        };
        let (tx, rx) = sync_channel::<Job>(QUEUE);
        let rx = Arc::new(Mutex::new(rx));
        let workers = (0..ENCODERS)
            .map(|i| {
                let rx = Arc::clone(&rx);
                std::thread::Builder::new()
                    .name(format!("rectilis-record-{i}"))
                    .spawn(move || encode_loop(&rx, size))
                    .map_err(|e| format!("cannot start an encoder: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Recorder {
            dir: dir.to_path_buf(),
            size,
            bgra,
            last: None,
            drawn: 0,
            frames: Vec::new(),
            readback_ms: Vec::new(),
            wait_ms: Vec::new(),
            error: None,
            tx: Some(tx),
            workers,
        })
    }

    /// Takes the frame just drawn: `read` reads it back (its time is `readback_ms`), and a
    /// picture that differs from the last one written is queued with `ms`, when it was drawn.
    pub fn frame(&mut self, ms: f64, read: impl FnOnce() -> Result<Vec<u8>, String>) {
        let frame = self.drawn;
        self.drawn += 1;
        if self.error.is_some() {
            return;
        }
        let t = Instant::now();
        let mut rgba = match read() {
            Ok(bytes) => bytes,
            Err(e) => {
                self.error = Some(format!("frame {frame} could not be read back: {e}"));
                return;
            }
        };
        self.readback_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let hash = xxh3_64(&rgba);
        if self.last == Some(hash) {
            return;
        }
        self.last = Some(hash);
        if self.bgra {
            for p in rgba.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
        }
        let file = format!("{:06}.png", self.frames.len());
        let job = Job {
            path: self.dir.join(&file),
            rgba,
        };
        let t = Instant::now();
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(job).is_ok());
        self.wait_ms.push(t.elapsed().as_secs_f64() * 1e3);
        if !sent {
            self.error = Some("an encoder stopped".to_string());
            return;
        }
        self.frames.push(RecordedFrame { file, frame, ms });
    }

    /// Waits for every picture to be written, writes the manifest and says what it cost.
    pub fn finish(mut self) -> RecordSummary {
        drop(self.tx.take());
        for w in std::mem::take(&mut self.workers) {
            let result = w
                .join()
                .unwrap_or_else(|_| Err("an encoder panicked".to_string()));
            if let Err(e) = result {
                self.error.get_or_insert(e);
            }
        }
        let manifest = Manifest {
            size: self.size,
            frames_drawn: self.drawn,
            frames: std::mem::take(&mut self.frames),
        };
        let path = self.dir.join(MANIFEST);
        let written = serde_json::to_string_pretty(&manifest)
            .map_err(|e| e.to_string())
            .and_then(|text| fs::write(&path, text + "\n").map_err(|e| e.to_string()));
        if let Err(e) = written {
            self.error
                .get_or_insert(format!("cannot write {}: {e}", path.display()));
        }
        RecordSummary {
            dir: self.dir.display().to_string(),
            frames_drawn: self.drawn,
            frames_written: manifest.frames.len(),
            readback_ms: Stats::of(&self.readback_ms),
            wait_ms: Stats::of(&self.wait_ms),
            error: self.error,
        }
    }
}

/// An encoder: takes pictures off the queue until it is closed.
fn encode_loop(rx: &Mutex<Receiver<Job>>, size: [u32; 2]) -> Result<(), String> {
    let mut failed = None;
    loop {
        let job = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
        let Ok(job) = job else {
            return failed.map_or(Ok(()), Err);
        };
        // After a failure the queue is still drained, so the frame loop never waits on it.
        if failed.is_none()
            && let Err(e) = write_png(&job.path, size, &job.rgba)
        {
            failed = Some(format!("cannot write {}: {e}", job.path.display()));
        }
    }
}

/// Writes RGBA8 bytes as an RGB PNG (the window is opaque).
fn write_png(path: &Path, [w, h]: [u32; 2], rgba: &[u8]) -> Result<(), String> {
    let rgb: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let file = fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())
}
