// SPDX-License-Identifier: MIT OR Apache-2.0
//! A synthetic OASIS layout shaped like a system on chip, with a deep and uneven hierarchy, for
//! trying the viewer's depth on something like a real chip. Nothing in it comes from a real
//! design: every cell is drawn here, from a seeded random generator, and the file carries
//! `RECTILIS_SYNTHETIC`.
//!
//! The hierarchy, with each cell's levels below it (a leaf is 0):
//!
//! - `TOP` (14): `CORE` and four `PAD_SIDE`s round it.
//! - `CORE` (13): a grid of clusters `CL_<n>` (12), each two by two subsystems `SUB_<n>`, some
//!   turned a quarter.
//! - `SUB_<n>` (11 with the analog block, else 7): logic blocks, an SRAM and, in every third, the
//!   analog block.
//! - Logic: `BLK_<n>` (5), rows `ROW_<n>` (4), composite cells `SCX_<n>` (3), standard cells
//!   `SC_<n>` (2), `VIA_STACK` (1), `VIA1`, `VIA2`, `CT` (0).
//! - SRAM: `SRAM_<n>` (6), `SRAM_BANK` (5), `SRAM_COL` (3), `BIT2` (2), `BIT` (1).
//! - Analog: `ANA_TOP` (10), `ANA_L8` to `ANA_L1` (9 to 2), `ANA_UNIT` (1), `ANA_DEV` (0).
//! - Pads: `PAD_SIDE` (3), `PAD_IO` (2), `ESD` (1), `ESD_F` (0).
//!
//! Most of the bytes are the logic blocks, each with its own routing; the generator writes blocks
//! until the file reaches the target size, then the cells that place them. Rows, the SRAM and the
//! analog block are shared, and repetitions keep the arrays small.
use std::cell::Cell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::rc::Rc;

use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rectilis_geom::Point;
use rectilis_oasis::{
    Element, NameRef, OasisStreamWriter, Placement, PropValue, Property, Rectangle, Repetition,
    StreamWriteOptions, Text,
};

/// Levels below `TOP`.
pub const SOC_DEPTH: u32 = 14;

#[derive(Clone, Copy, Debug)]
/// What to generate: how big, and from which seed.
pub struct SocOptions {
    /// The file is written to at least this size, and not much past it.
    pub target_bytes: u64,
    /// The seed, so that two runs write the same file.
    pub seed: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// What was generated.
pub struct SocReport {
    /// How many bytes were written.
    pub bytes: u64,
    /// How many cells the file holds.
    pub cells: u64,
    /// Levels below `TOP`.
    pub depth: u32,
}

// Layers.
const DIFF: u64 = 1;
const POLY: u64 = 2;
const CONT: u64 = 3;
const M1: u64 = 4;
const VIA1: u64 = 5;
const M2: u64 = 6;
const VIA2: u64 = 7;
const M3: u64 = 8;
const NWELL: u64 = 10;
const SRAM_MARK: u64 = 20;
const PAD: u64 = 30;
const ANALOG: u64 = 40;
const LABEL: u64 = 50;

/// Standard cell height and placement site width, in dbu (1 nm).
const ROW_H: i64 = 2_720;
const SITE: i64 = 460;
/// Sites in a row, rows in a logic block, distinct standard and composite cells, distinct rows.
const ROW_SITES: i64 = 400;
const BLOCK_ROWS: i64 = 64;
const STD_CELLS: usize = 48;
const COMPOSITES: usize = 8;
const ROWS: usize = 128;
/// Routing rectangles in a logic block.
const STRAPS: usize = 8_000;
/// Logic blocks a subsystem places; every third subsystem has the analog block.
const BLOCKS_PER_SUB: usize = 3;
const ANALOG_EVERY: usize = 3;
const SRAMS: usize = 4;
const ANALOG_LEVELS: u32 = 8;

const ROW_W: i64 = ROW_SITES * SITE;
const BLOCK_H: i64 = BLOCK_ROWS * ROW_H;

struct Counting<W> {
    inner: W,
    n: Rc<Cell<u64>>,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let k = self.inner.write(buf)?;
        self.n.set(self.n.get() + k as u64);
        Ok(k)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The writer, with each written cell's levels below it and its extent from (0, 0).
struct Gen {
    w: OasisStreamWriter<Counting<BufWriter<File>>>,
    written: Rc<Cell<u64>>,
    rng: ChaCha8Rng,
    depth: HashMap<String, u32>,
    size: HashMap<String, (i64, i64)>,
    /// The cell being written: its name and levels below it so far.
    open: Option<(String, u32)>,
}

impl Gen {
    fn begin(&mut self, name: &str) -> io::Result<()> {
        self.w.begin_cell(name, &[])?;
        self.open = Some((name.to_string(), 0));
        Ok(())
    }

    /// Ends the cell, `w` by `h` from (0, 0).
    fn end(&mut self, w: i64, h: i64) -> io::Result<()> {
        self.w.end_cell()?;
        let (name, depth) = self.open.take().expect("a cell is open");
        self.depth.insert(name.clone(), depth);
        self.size.insert(name, (w, h));
        Ok(())
    }

    fn size(&self, name: &str) -> (i64, i64) {
        self.size[name]
    }

    fn rect(&mut self, layer: u64, x: i64, y: i64, w: i64, h: i64) -> io::Result<()> {
        self.rect_rep(layer, x, y, w, h, None)
    }

    fn rect_rep(
        &mut self,
        layer: u64,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        repetition: Option<Repetition>,
    ) -> io::Result<()> {
        self.w.element(&Element::Rectangle(Rectangle {
            layer,
            datatype: 0,
            at: Point::new(x, y),
            width: w.max(1) as u64,
            height: h.max(1) as u64,
            repetition,
            properties: vec![],
        }))
    }

    fn text(&mut self, s: &str, x: i64, y: i64) -> io::Result<()> {
        self.w.element(&Element::Text(Text {
            string: NameRef::Name(s.to_string()),
            layer: LABEL,
            texttype: 0,
            at: Point::new(x, y),
            repetition: None,
            properties: vec![],
        }))
    }

    /// Places `cell` so that, turned `quarter` quarter turns anticlockwise (and mirrored in x
    /// first when `flip`), its extent's lower left corner is at (`x`, `y`).
    fn place(
        &mut self,
        cell: &str,
        x: i64,
        y: i64,
        quarter: u8,
        flip: bool,
        repetition: Option<Repetition>,
    ) -> io::Result<()> {
        let (w, h) = self.size(cell);
        // Where (0, 0) of the cell lands, relative to the turned extent's corner.
        let (dx, dy) = match (quarter % 4, flip) {
            (0, false) => (0, 0),
            (0, true) => (0, h),
            (1, false) => (h, 0),
            (1, true) => (0, 0),
            (2, false) => (w, h),
            (2, true) => (w, 0),
            (3, false) => (0, w),
            (3, true) => (h, w),
            _ => unreachable!(),
        };
        let below = self.depth[cell] + 1;
        if let Some((_, d)) = self.open.as_mut() {
            *d = (*d).max(below);
        }
        self.w.element(&Element::Placement(Placement {
            cell: NameRef::Name(cell.to_string()),
            at: Point::new(x + dx, y + dy),
            flip,
            magnification: 1.0,
            angle_deg: f64::from(quarter % 4) * 90.0,
            repetition,
            properties: vec![],
        }))
    }

    /// `count` copies a step apart; one copy needs no repetition.
    fn line(count: u64, dx: i64, dy: i64) -> Option<Repetition> {
        (count > 1).then(|| Repetition::Line {
            count,
            step: Point::new(dx, dy),
        })
    }

    /// `cols` by `rows` copies; a grid one wide or high is a line.
    fn grid(cols: u64, rows: u64, dx: i64, dy: i64) -> Option<Repetition> {
        match (cols, rows) {
            (1, n) => Gen::line(n, 0, dy),
            (n, 1) => Gen::line(n, dx, 0),
            _ => Some(Repetition::Grid {
                cols,
                rows,
                col_step: Point::new(dx, 0),
                row_step: Point::new(0, dy),
            }),
        }
    }
}

/// Writes `path`: see the module documentation.
pub fn generate_soc(path: &Path, opts: &SocOptions) -> io::Result<SocReport> {
    let written = Rc::new(Cell::new(0));
    let out = Counting {
        inner: BufWriter::new(File::create(path)?),
        n: written.clone(),
    };
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default())?;
    w.file_property(&Property {
        name: NameRef::Name("RECTILIS_SYNTHETIC".to_string()),
        values: vec![PropValue::AString(
            "generated by gen-soc; not a real design".to_string(),
        )],
        standard: false,
    })?;
    let mut g = Gen {
        w,
        written,
        rng: ChaCha8Rng::seed_from_u64(opts.seed),
        depth: HashMap::new(),
        size: HashMap::new(),
        open: None,
    };
    primitives(&mut g)?;
    std_cells(&mut g)?;
    rows(&mut g)?;
    sram(&mut g)?;
    analog(&mut g)?;
    pads(&mut g)?;
    // Logic blocks until the file reaches the target, and enough for every SRAM to be placed
    // (each subsystem places one, in turn), so every cell is under the top.
    let mut blocks = 0;
    while blocks < SRAMS * BLOCKS_PER_SUB || g.written.get() < opts.target_bytes {
        block(&mut g, blocks)?;
        blocks += 1;
    }
    let subs = blocks.div_ceil(BLOCKS_PER_SUB);
    for s in 0..subs {
        subsystem(&mut g, s, blocks)?;
    }
    let clusters = subs.div_ceil(4);
    for c in 0..clusters {
        cluster(&mut g, c, subs)?;
    }
    core(&mut g, clusters)?;
    top(&mut g)?;
    let cells = g.depth.len() as u64;
    let depth = g.depth["TOP"];
    let mut inner = g.w.finish()?;
    inner.flush()?;
    drop(inner);
    Ok(SocReport {
        bytes: std::fs::metadata(path)?.len(),
        cells,
        depth,
    })
}

fn primitives(g: &mut Gen) -> io::Result<()> {
    g.begin("CT")?;
    g.rect(CONT, 0, 0, 170, 170)?;
    g.end(170, 170)?;
    for (name, cut, below, above) in [("VIA1", VIA1, M1, M2), ("VIA2", VIA2, M2, M3)] {
        g.begin(name)?;
        g.rect(below, 0, 0, 260, 260)?;
        g.rect(cut, 45, 45, 170, 170)?;
        g.rect(above, 0, 0, 260, 260)?;
        g.end(260, 260)?;
    }
    g.begin("VIA_STACK")?;
    g.place("VIA1", 0, 0, 0, false, None)?;
    g.place("VIA2", 0, 0, 0, false, None)?;
    g.end(260, 260)?;
    for (name, sites) in [("FILL_1", 1), ("FILL_4", 4)] {
        g.begin(name)?;
        g.rect(M1, 0, 0, sites * SITE, 170)?;
        g.rect(M1, 0, ROW_H - 170, sites * SITE, 170)?;
        g.end(sites * SITE, ROW_H)?;
    }
    Ok(())
}

/// `SC_<k>`: rails, a well, diffusion, poly fingers, contacts and a pin via stack. `SCX_<k>`: two
/// or three standard cells side by side.
fn std_cells(g: &mut Gen) -> io::Result<()> {
    for k in 0..STD_CELLS {
        let sites = 2 + (k as i64 % 10);
        let (w, h) = (sites * SITE, ROW_H);
        g.begin(&format!("SC_{k}"))?;
        g.rect(NWELL, 0, h / 2, w, h / 2)?;
        g.rect(M1, 0, 0, w, 170)?;
        g.rect(M1, 0, h - 170, w, 170)?;
        g.rect(DIFF, 100, 400, w - 200, 600)?;
        g.rect(DIFF, 100, h - 1_000, w - 200, 600)?;
        let fingers = (sites - 1).max(1);
        g.rect_rep(
            POLY,
            SITE / 2,
            250,
            150,
            h - 500,
            Gen::line(fingers as u64, SITE, 0),
        )?;
        g.place("CT", 150, 600, 0, false, Gen::line(fingers as u64, SITE, 0))?;
        let pins = 1 + k % 3;
        for p in 0..pins {
            let x = g.rng.random_range(0..(w - 260).max(1));
            g.place("VIA_STACK", x, 1_100 + p as i64 * 300, 0, false, None)?;
            g.rect(M1, x, 1_100 + p as i64 * 300, 260, 260)?;
        }
        g.end(w, h)?;
    }
    for k in 0..COMPOSITES {
        let parts = 2 + k % 2;
        g.begin(&format!("SCX_{k}"))?;
        let mut x = 0;
        for p in 0..parts {
            let cell = format!("SC_{}", (k * 5 + p * 7) % STD_CELLS);
            g.place(&cell, x, 0, 0, false, None)?;
            x += g.size(&cell).0;
        }
        g.end(x, ROW_H)?;
    }
    Ok(())
}

/// `ROW_<r>`: standard and composite cells picked at random across a row, the gaps filled. Each
/// row starts with a cell in turn, so every standard and composite cell and both fillers are
/// placed somewhere.
fn rows(g: &mut Gen) -> io::Result<()> {
    for r in 0..ROWS {
        g.begin(&format!("ROW_{r}"))?;
        let mut x = 0;
        let mut first = vec![format!("SC_{}", r % STD_CELLS)];
        if r < COMPOSITES {
            first.push(format!("SCX_{r}"));
        }
        if r == 0 {
            first.extend(["FILL_1".to_string(), "FILL_4".to_string()]);
        }
        for cell in first {
            g.place(&cell, x, 0, 0, false, None)?;
            x += g.size(&cell).0;
        }
        while x < ROW_W {
            let cell = if g.rng.random_range(0..6) == 0 {
                format!("SCX_{}", g.rng.random_range(0..COMPOSITES))
            } else {
                format!("SC_{}", g.rng.random_range(0..STD_CELLS))
            };
            let w = g.size(&cell).0;
            if x + w > ROW_W {
                break;
            }
            // Mirrored about the cell's vertical middle half the time.
            let mirror = g.rng.random_bool(0.5);
            g.place(&cell, x, 0, if mirror { 2 } else { 0 }, mirror, None)?;
            x += w;
            if g.rng.random_range(0..8) == 0 {
                let n = g.rng.random_range(1..4);
                g.place("FILL_1", x, 0, 0, false, Gen::line(n, SITE, 0))?;
                x += n as i64 * SITE;
            }
        }
        let rest = (ROW_W - x).max(0) / SITE;
        if rest >= 4 {
            g.place(
                "FILL_4",
                x,
                0,
                0,
                false,
                Gen::line((rest / 4) as u64, 4 * SITE, 0),
            )?;
            x += rest / 4 * 4 * SITE;
        }
        let ones = (ROW_W - x).max(0) / SITE;
        if ones > 0 {
            g.place("FILL_1", x, 0, 0, false, Gen::line(ones as u64, SITE, 0))?;
        }
        g.end(ROW_W, ROW_H)?;
    }
    Ok(())
}

/// `BLK_<n>`: rows from the shared ones, every other row mirrored, and its own power grid and
/// routing on M2 and M3.
fn block(g: &mut Gen, n: usize) -> io::Result<()> {
    let name = format!("BLK_{n}");
    g.begin(&name)?;
    for r in 0..BLOCK_ROWS {
        // The first blocks take the rows in turn, so every row is placed.
        let row = format!("ROW_{}", (n * BLOCK_ROWS as usize + r as usize) % ROWS);
        g.place(&row, 0, r * ROW_H, 0, r % 2 == 1, None)?;
    }
    g.rect_rep(M3, 0, 0, 1_600, BLOCK_H, Gen::line(10, ROW_W / 10, 0))?;
    g.place(
        "VIA_STACK",
        600,
        0,
        0,
        false,
        Gen::grid(10, BLOCK_ROWS as u64, ROW_W / 10, ROW_H),
    )?;
    for i in 0..STRAPS {
        let across = i % 2 == 0;
        let len = g.rng.random_range(2_000..40_000);
        let (x, y) = (
            g.rng.random_range(0..ROW_W - 2_000),
            g.rng.random_range(0..BLOCK_H - 2_000),
        );
        if across {
            g.rect(M2, x, y, len.min(ROW_W - x), 140)?;
        } else {
            g.rect(M3, x, y, 140, len.min(BLOCK_H - y))?;
        }
    }
    g.text(&name, ROW_W / 2, BLOCK_H / 2)?;
    g.end(ROW_W, BLOCK_H)
}

/// The SRAM: bit cells mirrored four ways in `BIT2`, a column of them, a bank of columns over a
/// row of sense amplifiers, and `SRAM_<n>` of banks with a decoder.
fn sram(g: &mut Gen) -> io::Result<()> {
    g.begin("BIT")?;
    g.rect(DIFF, 50, 100, 400, 200)?;
    g.rect(DIFF, 50, 400, 400, 200)?;
    g.rect(POLY, 0, 250, 500, 80)?;
    g.rect(M1, 0, 0, 500, 60)?;
    g.place("CT", 165, 265, 0, false, None)?;
    g.end(500, 700)?;
    g.begin("BIT2")?;
    g.place("BIT", 0, 0, 0, false, None)?;
    g.place("BIT", 0, 700, 0, true, None)?;
    g.place("BIT", 500, 0, 2, true, None)?;
    g.place("BIT", 500, 700, 2, false, None)?;
    g.end(1_000, 1_400)?;
    let col_h = 64 * 1_400;
    g.begin("SRAM_COL")?;
    g.place("BIT2", 0, 0, 0, false, Gen::line(64, 0, 1_400))?;
    g.rect_rep(M2, 0, 0, 1_000, 100, Gen::line(64, 0, 1_400))?;
    g.end(1_000, col_h)?;
    let cols = ROW_W / 1_000;
    g.begin("SRAM_BANK")?;
    g.place("ROW_0", 0, 0, 0, false, None)?;
    g.place(
        "SRAM_COL",
        0,
        ROW_H,
        0,
        false,
        Gen::line(cols as u64, 1_000, 0),
    )?;
    g.rect(SRAM_MARK, 0, 0, ROW_W, ROW_H + col_h)?;
    g.end(ROW_W, ROW_H + col_h)?;
    let (bw, bh) = g.size("SRAM_BANK");
    for n in 0..SRAMS {
        let banks = 1 + (n % 2) as u64;
        g.begin(&format!("SRAM_{n}"))?;
        for r in 0..8 {
            g.place(&format!("ROW_{}", 1 + r), r * ROW_H, 0, 1, false, None)?;
        }
        let x0 = 8 * ROW_H + 2_000;
        g.place(
            "SRAM_BANK",
            x0,
            0,
            0,
            false,
            Gen::grid(banks, 2, bw + 2_000, bh + 2_000),
        )?;
        g.text(&format!("SRAM_{n}"), x0, bh)?;
        g.end(x0 + banks as i64 * (bw + 2_000), 2 * bh + 2_000)?;
    }
    Ok(())
}

/// The analog block: a unit of matched devices, wrapped in `ANALOG_LEVELS` levels that each
/// place the one below twice (the second turned a half), alternating across and up, with a guard
/// ring round each.
fn analog(g: &mut Gen) -> io::Result<()> {
    g.begin("ANA_DEV")?;
    g.rect(DIFF, 0, 0, 1_000, 600)?;
    g.rect(POLY, 450, 0, 100, 600)?;
    g.rect(ANALOG, 0, 0, 1_000, 600)?;
    g.end(1_000, 600)?;
    g.begin("ANA_UNIT")?;
    g.place("ANA_DEV", 0, 0, 0, false, Gen::grid(4, 4, 1_200, 800))?;
    g.end(4_600, 3_000)?;
    let mut below = "ANA_UNIT".to_string();
    for level in 1..=ANALOG_LEVELS {
        let name = format!("ANA_L{level}");
        let (w, h) = g.size(&below);
        let ring = 400;
        let across = level % 2 == 1;
        let (nw, nh) = if across {
            (2 * w + 3 * ring, h + 2 * ring)
        } else {
            (w + 2 * ring, 2 * h + 3 * ring)
        };
        g.begin(&name)?;
        g.place(&below, ring, ring, 0, false, None)?;
        if across {
            g.place(&below, w + 2 * ring, ring, 2, false, None)?;
        } else {
            g.place(&below, ring, h + 2 * ring, 2, false, None)?;
        }
        g.rect(DIFF, 0, 0, nw, 200)?;
        g.rect(DIFF, 0, nh - 200, nw, 200)?;
        g.rect(DIFF, 0, 0, 200, nh)?;
        g.rect(DIFF, nw - 200, 0, 200, nh)?;
        g.end(nw, nh)?;
        below = name;
    }
    let (w, h) = g.size(&below);
    g.begin("ANA_TOP")?;
    g.place(&below, 0, 0, 0, false, None)?;
    g.place(
        "CT",
        0,
        h + 500,
        0,
        false,
        Gen::line(w as u64 / 2_000, 2_000, 0),
    )?;
    g.text("ANA_TOP", w / 2, h / 2)?;
    g.end(w, h + 700)
}

/// `PAD_IO`: a pad over an ESD of repeated fingers, with a grid of via stacks. `PAD_SIDE`, a
/// line of them as long as the core, is written with the top.
fn pads(g: &mut Gen) -> io::Result<()> {
    g.begin("ESD_F")?;
    g.rect(DIFF, 0, 0, 400, 8_000)?;
    g.rect(M1, 100, 0, 200, 8_000)?;
    g.end(400, 8_000)?;
    g.begin("ESD")?;
    g.place("ESD_F", 0, 0, 0, false, Gen::line(40, 600, 0))?;
    g.end(24_000, 8_000)?;
    g.begin("PAD_IO")?;
    g.rect(PAD, 0, 0, 60_000, 60_000)?;
    g.rect(M3, 5_000, 5_000, 50_000, 50_000)?;
    g.place("ESD", 18_000, 62_000, 0, false, None)?;
    g.place(
        "VIA_STACK",
        10_000,
        10_000,
        0,
        false,
        Gen::grid(10, 10, 4_000, 4_000),
    )?;
    g.end(60_000, 70_000)
}

/// `SUB_<s>`: three logic blocks side by side, an SRAM after them, and in every third the analog
/// block above.
fn subsystem(g: &mut Gen, s: usize, blocks: usize) -> io::Result<()> {
    g.begin(&format!("SUB_{s}"))?;
    let mut x = 0;
    for b in 0..BLOCKS_PER_SUB {
        let blk = format!("BLK_{}", (s * BLOCKS_PER_SUB + b) % blocks);
        g.place(&blk, x, 0, 0, false, None)?;
        x += ROW_W + 5_000;
    }
    let sram = format!("SRAM_{}", s % SRAMS);
    let (sw, sh) = g.size(&sram);
    g.place(&sram, x, 0, 0, false, None)?;
    let w = x + sw;
    let mut h = sh.max(BLOCK_H);
    if s.is_multiple_of(ANALOG_EVERY) {
        let (_, ah) = g.size("ANA_TOP");
        g.place("ANA_TOP", 0, h + 5_000, 0, false, None)?;
        h += 5_000 + ah;
    }
    g.end(w, h)
}

/// `CL_<c>`: two by two subsystems, the second row turned a half.
fn cluster(g: &mut Gen, c: usize, subs: usize) -> io::Result<()> {
    let names: Vec<String> = (0..4)
        .map(|i| format!("SUB_{}", (c * 4 + i) % subs))
        .collect();
    let cw = names.iter().map(|n| g.size(n).0).max().unwrap_or(0) + 20_000;
    let ch = names.iter().map(|n| g.size(n).1).max().unwrap_or(0) + 20_000;
    g.begin(&format!("CL_{c}"))?;
    for (i, sub) in names.iter().enumerate() {
        let (col, row) = ((i % 2) as i64, (i / 2) as i64);
        g.place(
            sub,
            col * cw,
            row * ch,
            if row == 1 { 2 } else { 0 },
            false,
            None,
        )?;
    }
    g.end(2 * cw, 2 * ch)
}

/// `CORE`: the clusters on a grid with about as many columns as make it square.
fn core(g: &mut Gen, clusters: usize) -> io::Result<()> {
    let (pw, ph) = (0..clusters).fold((0, 0), |(w, h), c| {
        let (cw, ch) = g.size(&format!("CL_{c}"));
        (w.max(cw), h.max(ch))
    });
    let (pw, ph) = (pw + 50_000, ph + 50_000);
    let side = (clusters as f64 * ph as f64 / pw as f64)
        .sqrt()
        .round()
        .clamp(1.0, clusters.max(1) as f64) as usize;
    g.begin("CORE")?;
    for c in 0..clusters {
        let (col, row) = ((c % side) as i64, (c / side) as i64);
        g.place(&format!("CL_{c}"), col * pw, row * ph, 0, false, None)?;
    }
    let rows = clusters.div_ceil(side) as i64;
    g.end(side as i64 * pw, rows * ph)
}

/// `TOP`: the core inside a square ring of pad sides, each turned to face it.
fn top(g: &mut Gen) -> io::Result<()> {
    let (cw, ch) = g.size("CORE");
    let gap = 100_000;
    let pitch = 80_000;
    let pads = ((cw.max(ch) + 2 * gap) / pitch).max(1);
    let inner = pads * pitch;
    g.begin("PAD_SIDE")?;
    g.place(
        "PAD_IO",
        10_000,
        0,
        0,
        false,
        Gen::line(pads as u64, pitch, 0),
    )?;
    g.text("PAD_SIDE", inner / 2, 30_000)?;
    g.end(inner, 70_000)?;
    let sh = g.size("PAD_SIDE").1;
    let (inner_w, inner_h) = (inner, inner);
    g.begin("TOP")?;
    g.place(
        "CORE",
        sh + (inner - cw) / 2,
        sh + (inner - ch) / 2,
        0,
        false,
        None,
    )?;
    g.place("PAD_SIDE", sh, 0, 0, false, None)?;
    g.place("PAD_SIDE", sh + inner_w, sh, 1, false, None)?;
    g.place("PAD_SIDE", sh, sh + inner_h, 2, false, None)?;
    g.place("PAD_SIDE", 0, sh, 3, false, None)?;
    g.text("TOP", sh + inner_w / 2, sh + inner_h / 2)?;
    g.end(inner_w + 2 * sh, inner_h + 2 * sh)
}
