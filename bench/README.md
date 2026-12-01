# Benchmarks

The target is two 10 GB-class files, one hierarchical and one flat. The 10 GB files can be
generated (commands below). Every measurement taken so far is a timing on one laptop, so the rows
are kept in the owner's notes, outside this repository; what this harness writes on your machine
goes to `bench/out/RESULTS.md`, which is git-ignored. Do not
read the 1 GiB figures as the 10 GB result: index build time, memory and query latency all depend
on size in ways one point does not show.

## Getting the files

The real design is Caravel (`user_proj_example.gds`, 53 MB), fetched outside the repository:

```sh
scripts/fetch-fixtures.sh                 # into $RECTILIS_FIXTURES_DIR, or ~/.cache/rectilis/fixtures
SEED=${RECTILIS_FIXTURES_DIR:-$HOME/.cache/rectilis/fixtures}/caravel_user_project/gds/user_proj_example.gds
LARGE=${RECTILIS_FIXTURES_DIR:-$HOME/.cache/rectilis/fixtures}/large
mkdir -p "$LARGE"
cargo build --release -p rectilis-fixtures -p rectilis-cli
target/release/gen-large --from "$SEED" --out "$LARGE/hier-1g.oas" --target-bytes 1G --mode hier
target/release/gen-large --from "$SEED" --out "$LARGE/flat-1g.oas" --target-bytes 1G --mode flat
```

`gen-large` writes fragmented, shifted copies of the seed's top through the streaming OASIS
writer (strict, CBLOCKs of at most 1 MiB), so memory stays bounded however large the output is.
Each copy is shifted by a seeded random offset within 1,000 database units and has every polygon
edge split into two to four collinear segments, so the data compresses like fragmented post-OPC
geometry rather than like a repeated cell.

- `--mode hier` writes the seed's other cells once, unchanged, then a cell `COPY_<n>` per copy
  of the top (its own elements fragmented and shifted, and its placements of the shared cells
  moved with it), then a `TOP` that places every copy. N copies hold N times the seed's
  instances (Caravel: 487,167 each), so the file exercises hierarchy walking and the instance
  R-trees. Memory is the parsed seed.
- `--mode flat` flattens the seed's top once and writes every copy's polygons into one cell
  `TOP`. Caravel's top flattens to 20.35 million polygons and 2.3 million texts, so one copy is
  about 430 MB and a 1 GiB target is three copies; the generator then holds about 2.2 GiB (the
  flattened seed).

For the 10 GB files use `--target-bytes 10G` (hierarchical: 10.7 GB, 2,772 copies, about 19
minutes, generator peak about 0.4 GiB; flat: 10.8 GB, 25 copies, about 17 minutes, generator peak
about 2.2 GiB):

```sh
target/release/gen-large --from "$SEED" --out "$LARGE/hier-10g.oas" --target-bytes 10G --mode hier
target/release/gen-large --from "$SEED" --out "$LARGE/flat-10g.oas" --target-bytes 10G --mode flat
```

**Disk for the 10 GB runs.** A cold `rectilis index` writes a work directory (`<file>.rctidx.tmp.*.work`)
beside the index. The rule, the measured 1 GiB peaks and the 10 GB figures to plan for are in
[Temporary disk of an index build](#temporary-disk-of-an-index-build) below. The 55 GB (hierarchical)
and 92 GB (flat) that task 15g projected, and the work-directory peaks of 2.709 and 6.507 times the
source it measured at 1 GiB, are the state before task 15h (they count the work directory only,
on `ce715aa`); they no longer hold. Hold only one file at a time and delete it and its index when its
rows are recorded.

`--fill` adds a repeated fill rectangle per copy; the benchmark files are made without it. Every
output carries the file property `RECTILIS_SYNTHETIC`. The same seed and options give the same bytes.

Caravel itself, and the same design as OASIS (strict and non-strict), are benchmarked too: they are real data, and the
strict/non-strict pair compares query latency on cells that have no random access.

The many-cell design (300,000 cells with 8 placements each, as non-strict OASIS, strict OASIS and GDSII)
is made by the ignored test `three_hundred_thousand_cells` in `crates/rectilis-index/tests/many_cells.rs`:

```sh
RECTILIS_BENCH_DIR=$LARGE/many cargo test --release -p rectilis-index --test many_cells -- --ignored --nocapture three_hundred_thousand_cells
```

It writes `many.oas`, `many.strict.oas` and `many.gds` there. They have 300,001 top cells, so `run.sh` does not
apply; round 6 timed `rectilis index --force --json --quiet` on each (median of 3, under
`/usr/bin/time -l`).

Generated files are large. Keep them outside the repository, and delete them (and their
`.rctidx` files) when a run is finished.

### Two revisions of a real design, for `rectilis diff`

A diff of two revisions needs two files that are revisions of one layout, and `caravel_user_project`
is the design in these benchmarks whose history is public. Three pairs were used on 2026-11-03; each
is two *consecutive* revisions of the one file, with nothing between them that touched it (the
history of a path is `gh api "repos/efabless/caravel_user_project/commits?path=<path>"`). Fetch a
revision of a file without cloning the repository:

```sh
REVS=${RECTILIS_FIXTURES_DIR:-$HOME/.cache/rectilis/fixtures}/caravel-revs
for rev in 2e1a98786d4ecb24aae23bb137b8fa78513e13fa bc66d453285fdc5b40660d710e63043bfe206c09; do
  mkdir -p "$REVS/${rev:0:8}"
  curl -fsSL "https://raw.githubusercontent.com/efabless/caravel_user_project/$rev/gds/user_proj_example.gds" \
    -o "$REVS/${rev:0:8}/user_proj_example.gds"
done
shasum -a 256 "$REVS"/*/user_proj_example.gds
```

| pair | file | sha256 of each side |
| ---- | ---- | ------------------- |
| `2e1a98786d4ecb24aae23bb137b8fa78513e13fa` ("reharden `user_proj_example` using `13/07/2023` OpenLane", 53,408,770 bytes) to `bc66d453285fdc5b40660d710e63043bfe206c09` ("update `user_proj_example` implementation", 53,389,042 bytes) | `gds/user_proj_example.gds` | `37f470d7d4298245992a7e1a2d4cb0e74d20af0528fdd4532fdcb68cad02952d`, `e099509c8e7af92860ef41d09dcaacfaa4f80a914a104b673eaf0c63143672f7` |
| `e3419aba35b9164551d2e2250b7828de4894d1ef` ("make user_project_wrapper hierarchal again") to `639bc815d1c709a543e0ff395aec2ca6438c2732` ("fixed max slew vios") | `gds/user_proj_example.gds` | `76bacb4b46a7b7940ff68898b51e9469b46e677e4ddbe61ed6f68fce86bb8331`, `76ef0203543a37c959f0c271bd0ee3854e5d16f7c4d9bab48ed06df3f571197f` |
| `639bc815d1c709a543e0ff395aec2ca6438c2732` to `2b2e6734d4e414eb5966a079f1c05bb7a1577943` ("update `user_project_wrapper` with the latest `user_proj_example`") | `gds/user_project_wrapper.gds` | `4c9719673bcfdfe4b0d7198501f0345ade84a29ff4ed6a2074693f2e5e0a32d7`, `005c1d1974d4a9c77b17d6f4757efe6e2452b884c281442e02005b8043595a82` |

The second file of the first pair is byte for byte the repository's own fixture: the sha256 above is
the one in `fixtures/external-manifest/caravel_user_project.sha256`, although
`scripts/fetch-fixtures.sh` pins the later commit `f534826abc72af4f9d467446b8b82c9471df68da`, which
did not touch that file. So the first pair is the repository fixture and its predecessor. `bench/run.sh` does not time `diff`; those measurements were taken by hand with
`/usr/bin/time -l` on `rectilis diff --json --quiet`, three runs
a mode, both indexes built first. `rectilis diff` **exits 4** when the two layouts differ, which a
script around it has to accept as a verdict rather than treat as a failure.

## Running

```sh
cargo build --release -p rectilis-cli
bench/run.sh "$LARGE/hier-1g.oas"
bench/run.sh "$SEED" --whole-die          # adds whole-die renders at 256, 1024, 2048 and 4096 px; --window one-copy=x1,y1,x2,y2 adds a named window
```

Options: `--machine "text"` (default: the CPU, RAM and thread count of this machine), `--kind`,
`--repeat N` (warm measurements are the median of N runs, default 3). Check free memory before a
large run. One row per measurement is appended to `bench/out/RESULTS.md`, which is created with its
header when it is missing (`RECTILIS_RESULTS` names another file); the raw JSON of the last run is kept in `bench/out/` (git-ignored).

## What is measured

| Measurement | What it is |
| ----------- | ---------- |
| `rectilis index (cold)` | `rectilis index --force`: the index built from nothing. Notes give the index size, its ratio to the source, instances and bytes per instance. |
| `rectilis stats (warm)`, `rectilis info (warm)` | `rectilis stats` with the index already built: opening the index and summing the per-layer counts; `rectilis info`: the header and the source's features. |
| `rectilis render central 9% / 1% / 0.01% window (warm)`, `window <label>` | A 1024 px wide render of a centred window of that share of the top's area, or of a window given with `--window label=x1,y1,x2,y2`. The note states what the window held (shapes, densities, cell boxes, level-of-detail counters). Windows of different files hold different amounts, so compare them through the note, or use a `--window` that covers the same content in both. |
| `rectilis clip central 1% / 0.01% window (warm)` | `rectilis clip` of those windows to a scratch OASIS file; the note gives the shapes, instances and bytes written. |
| `rectilis render whole die N px (warm)` | With `--whole-die`: the whole top rendered N px wide (256, 1024, 2048 and 4096): the first view. Each named `--window` is also rendered 2048 px wide, with or without `--whole-die`. A render the memory budget refuses is recorded as `FAILED`. |

`kind` is `real` for a file without the `RECTILIS_SYNTHETIC` marker, and otherwise `hierarchical`
if the index found instances and `flat` if not (`--kind` overrides).

**Cold and warm.** Cold is an index that does not exist yet; warm is one that does.
A cold open also includes the first view; the `index` row plus the first `render` row
add up to it.
Cold here does not mean a cold page cache: dropping the operating system's file cache needs
privileges (`purge` on macOS, `echo 3 > /proc/sys/vm/drop_caches` on Linux), the script does not
do it, and a freshly generated file is mostly cached. Treat read-heavy numbers as warm-cache
numbers.

**Memory.** Peak RSS (`maximum resident set size`) counts every resident page of the process,
including the pages of the memory-mapped source file the build has read and not yet released, so
it can look larger than what the builder holds. On macOS `/usr/bin/time -l` also reports
`peak memory footprint`, which is closer to the memory the process owns; on Linux `rectilis index`
reports `RssAnon` (anonymous memory only, from `/proc/self/status`), which leaves out file-backed
pages. The results file keeps both columns, blank where the platform has no such figure; `RssAnon` is only
reported by `rectilis index`, so the warm rows leave it blank. The 2 GiB
budget in the plan is about the builder's own memory, so compare it with the footprint or
`RssAnon`.

`run.sh` decides `synthetic?` from `rectilis info --json`, which lists at most 64 of the file's own
properties (`properties_truncated` says when more were cut). In a non-strict OASIS file whose name
tables come after the properties, a property named by number cannot be resolved and shows as
`ref N`, so such a file would be labelled `no`; `gen-large` output is strict and unaffected. The
script stops if `rectilis info` fails. A gzip-wrapped file has no readable properties (`null`), so it is
labelled `unknown` (and its kind `unknown` unless `--kind` is given), not `no`.

## Disk and leaf size

`rectilis index --json` reports `tile_ratio` and `tables_ratio` (tile data and the cell, layer-count
and layer sections as fractions of the source) and `run.sh` copies them into its note, with the
instance-block bytes per instance record and whether the index is within the bound. The plan's
bound is the source plus 16 bytes per instance record plus 160 bytes per defined cell plus
64 KiB; the 160 bytes per cell is pending the owner's sign-off.

**Known limit.** Cells under about 75 bytes of source can exceed the amended bound. The
`deep_hierarchy` copies (about 45 bytes each, 556,076 cells) measured 16.97 MB over a 132.0 MB
bound. The per-cell term that file needs is about 190 bytes, not 160:
(index - source - 16 x instances - 64 KiB) / cells = 190.5 bytes there (189 bytes on the 2 MiB
file the test uses). Of the index's roughly 268 bytes per cell, 155 are tables, and the rest is
the source and the instance allowance that the bound already pays for. A cell must carry about
75 bytes of source (the 190 less the 160 allowed, plus the 45 it has) for the index to fit. No
design benchmarked here has cells that small. It is pinned by the ignored test
`index_of_deep_hierarchy_copies_stays_within_the_disk_bound` in `crates/rectilis-cli/tests/large.rs`.

**Leaf size.** Tiles are sized to about 256 KiB of raw data. A smaller leaf makes a window render
faster but compresses worse and leaves less margin under the bound on other dies; leaves come in
factor-of-4 steps, so there is nothing in between. The comparison (about 44 ms against 65 ms for
a 0.01 % window, 0.97 against 0.93 of the source) is from the task 15b review, which ran it on
one Caravel copy outside `run.sh`; it is not a `run.sh` measurement.

## Temporary disk of an index build

**The rule.** On files like the benchmark files, the disk an index build holds at once, its work
files plus the part of the index written so far, stays within the finished index plus the source:

    peak <= index size + source size

This is measured and pinned by a test, not proved. When the source is much smaller than its index
(a highly regular file whose CBLOCKs compress far better than the index does), the peak can reach
about twice the index; `max(index + source, 2 x index)` covers every fixture in the test. Take it as
an observed figure.

`rectilis index --json` reports the peak as `work_peak_bytes`, counted by the writers (every file the
build makes adds its bytes, every delete or truncation takes them off); `run.sh` puts it in the
index row's note as a multiple of the source and as the part past the final index. The test
`temporary_disk_is_bounded` in `crates/rectilis-index/tests/build.rs` pins the rule on its fixtures. The free disk a build
needs besides the source is that peak, confirmed at 10 GB on both files (see below). It is not a fixed multiple of the source, because the index
itself is 0.95 to 1.4 times the source on the benchmark files and can be more (see the known limit
above).

**Measured at 1 GiB** (`gen-large` files, `--mode hier` 1,076,956,274 bytes, `--mode flat`
1,300,420,882 bytes; work directory and temporary index sampled every 0.5 s, peak by kind, in
bytes). These figures are work plus partial index. Task 15g's earlier figures (2.709 and 6.507 times
the source) are the work directory alone, before 15h, so they are lower than the "before" rows here
by the index being written at the time.

| File | Build | instance spill | tile runs | tile output | sections | peak (work + index) | index | past the index |
| ---- | ----- | -------------- | --------- | ----------- | -------- | ------------------- | ----- | -------------- |
| hier | before 15h | 1,241,776,128 | 215,515,136 | 135,692,288 | 1,537,097,728 | 4,050,522,112 | 1,489,958,342 | 2.38 x source |
| hier | after | 601,763,840 | none | 128,438,272 | 1,520,103,424 | 1,542,930,432 | 1,489,958,342 | 0.05 x source |
| flat | before 15h | none | 8,128,172,032 | 1,208,217,600 | 1,239,789,568 | 8,473,124,864 | 1,237,251,483 | 5.56 x source |
| flat | after | none | 1,711,845,376 | 1,204,604,928 | 1,038,372,864 | 1,711,845,376 | 1,237,251,483 | 0.37 x source |

The kinds do not peak together, so the peak is less than their sum. The sampler counts allocated
blocks, so it reads a little above `work_peak_bytes` (1,494,152,642 and 1,713,396,005 after).

**Sample allocated blocks, never apparent size.** Publishing moves each section file into the
temporary index from its tail, so the first write of a section puts the index file's length at the
end of that section while only a chunk of it is allocated (the rest is a hole). A sampler that adds
`ls -l`, `stat -f %z` or `du -A` sizes counts the whole section in the index and again in the work
file until the move is done (at 1 GiB, 1.526 GB by blocks and 2.078 GB by apparent size, a 36% overcount; the raw
samples are not kept in the repository). Task 15m reported a peak of 24.30 GB with a 9.4 GB
transient in Publish on hier-10g; task 15n did not reproduce it, and its cause is unknown (15m's samples are gone, and its
sampler was plain `du`, which counts blocks). Sampled
by `st_blocks * 512` (`du` without `-A`), once a second, the hier-10g build (10,738,215,797 bytes,
index 14,856,572,844) peaked at 14,898,601,984 bytes, 0.2% over `work_peak_bytes` (14,860,767,148).
The test
`publishing_holds_the_data_once_by_allocated_blocks` (`crates/rectilis-index/tests/publish_disk.rs`)
samples both while publishing and fails if the blocks held exceed the index by more than a
few chunks.

**Measured at 10 GB** (round 5, `hier-10g.oas` 10,738,215,797 bytes and `flat-10g.oas` 10,847,115,181
bytes). The hierarchical row was re-measured by task 15n by allocated blocks, once a second (the raw
samples are not kept in the repository); the flat row is task 15m's, sampled by `du`.


| File | Expected (1 GiB ratio) | Counted by the build (`work_peak_bytes`) | Sampled peak, allocated blocks | Bound (index + source) |
| ---- | ---------------------- | ---------------------------------------- | ------------------------------ | ---------------------- |
| hierarchical 10 GB | about 15 GB | 14.86 GB (1.38 x source) | 14.90 GB (1.39 x source) | about 25.6 GB |
| flat 10 GB | about 14 GB | 14.21 GB (1.31 x source) | 14.21 GB (1.31 x source) | about 21.2 GB |

The rule holds at 10 GB on both files, and the counter matches the disk: the hierarchical build
rises through the tile phase to 13.9 GiB of sections and work files, then Publish moves the sections
into the index while the total stays at 13.85 GiB. Task 15m's first reading of this file, a peak of
24.30 GB with a 9.4 GB transient in Publish, was not reproduced by a blocks-sampled rebuild of the
same code, and its cause is unknown. Plan free disk
beside the source at about the measured peak (14.9 and 14.2 GB); with the source, about 25.6 GB and 25 GB. The flat figure comes from a second, disk-only
build of the same file (round 5).

Before 15h task 15g projected 55 GB and 92 GB for the same files, source and final index included,
from the work-directory peaks.

## The M3 set

M3 measures on `hier-1g.oas`, `flat-1g.oas`, `hier-3g.oas`, `hier-10g.oas` and `flat-10g.oas`, each
with its `.rctidx`, in `<fixtures directory>/large-m3/`, made with the `gen-large` options above
(`--from` Caravel, `--target-bytes 1G|3G|10G`, `--mode hier|flat`). They were kept between runs at
first, grew to 99 GB with the `-bbox` files and their indexes, and were deleted on 2026-11-16. Like
every generated large file, they are now made for a run and deleted after it (see `FIXTURES.md`).
`bench/tile-latency.sh FILE` measures the cost of one 256 x 256 tile on any of them.

## The viewer (`bench/view.sh`)

```sh
cargo build --release -p rectilis-viewer --features count-heap   # every run reports its live heap
cargo build --release -p rectilis-cli                            # for `rectilis info`
bench/view.sh "$LARGE/hier-10g-bbox.oas"                       # --budget BYTES, --repeat N, --machine "text"
```

`rectilis-view --bench SCRIPT --json OUT [--size WxH] [--memory-budget B] [--index PATH] [--record DIR] FILE` plays a
script on the real window: the `Document`, the tile scheduler, the renderer and egui around them.
Headless (the default) it draws offscreen at 60 frames a second, one point to a pixel, 1600 x 1000 unless
`--size` says otherwise; `--bench-window` plays the same script in a real eframe window. The JSON holds
everything it measured; `bench/view.sh` turns each finished run into a row of the results file.
An `OUT` that is a file the run reads - `FILE`, `--against`, a layout a view or list names, any
of their indexes, `SCRIPT` or another file named - by any name is refused (exit 1) before the run,
and so is a file there that is not an earlier report. `OUT` is written whole, through a file
renamed into place: a link there is replaced and the file it named is left as it was, and
`/dev/stdout` is written to as it is.

A script is `{"steps": [...]}` of `fit`, `zoom` (`factor`, over `frames`, about the middle of the
canvas or, with `"about": "content"`, about the drawn pixel nearest the middle in the last settled
view read back), `pan` (`x` and `y` in
canvas sizes, over `frames`), `window` (`rect` in dbu, or `fraction` of the top's box), `settle`,
`wait_ready`, `wait` (`seconds`), `snap` (a ruler snap at the middle of the canvas), `close`
(optionally when the build reaches `phase`) and `repeat` (`times`, `steps`). `bench/view-sweep.json`
is the warm sweep: fit and settle, a snap, fourteen zooms x2 over ten frames each about content and
followed by a settle (zooming about the middle went down into an empty part of `flat-1g.oas`: from
level 1 on its settled views were blank), eight half-screen pans each followed by a settle, and a zoom back out over 28 frames.
`bench/view-cold.json` is the cold open: fit, 30 s of frames, three zooms and back out (each settle
given 30 s) while the build runs, then the wait for the index and a settle.

`view.sh` runs, one process each: a cold open (the index built into `bench/out/scratch` with
`--index`, so the file's own index is untouched, then deleted), `--repeat` warm headless sweeps on the
file's own index (refused unless that index is fresh: build it first with `rectilis index FILE`), with
`--window` one warm windowed sweep (off by default, as it opens a window on the desktop), and three cold opens closed when the build is first seen in
its Scan, Tiles and Publish phases (with the build's temporary files counted at the close, up to 10 s
after it and after the process ends). It refuses to time a run while `cargo`, `rustc`, another `rectilis`,
`gen-large` or the Linux gate is running (`--allow-busy` records them instead), waits up to 5 minutes
before each run for the one-minute load to fall to the number of cores (a cold build can leave a load of
60 to 80 behind it on a ten-thread laptop), and keeps 15 GiB of disk
free plus 2.5 times the file for a cold build. A run that exits nonzero or writes no finished report
gets no row and stops the script, except a close whose phase passed between two frames (a small file),
which gets no row and lets the script go on.

What the fields mean (all times in milliseconds, the timeline from the open):

| Field | Meaning |
| ----- | ------- |
| `open_ms` | the first source (a preview or the index) is in the window |
| `first_outline_ms` | a drawn scene holds a cell outline |
| `tops_outlined_ms` | the drawn top cell's box is known and a drawn scene holds an outline (G1a); the window draws one top, the largest, and `tops_at_outline` counts the source's tops then |
| `tops_outlined_complete_ms` | the same in a complete frame: every visible tile drawn by its own scene, nothing waiting to upload |
| `tops_decoded_ms` | a complete frame of a source in which the top is decoded and every cell it places has a box |
| `first_density_ms` | a drawn scene holds coverage blocks of a layer (the neutral blocks of cells drawn as boxes do not count) |
| `first_complete_ms` | the index is in use and the view is settled: every visible tile exact, nothing left to upload, the scheduler idle |
| `ready_ms`, `close_ms` | the index in use; the close (the scheduler lets go, then the document) |
| `frame_ms` (`_loading`, `_ready`, `_warmup`) | the first three frames (pipelines, font atlas, first uploads) are `frame_ms_warmup` only; headless: a frame's CPU work (egui's run of the window, tessellation, encoding and the canvas's `prepare`); the GPU wait after it is `gpu_ms`. Window: the window's own work plus the callback |
| `prepare_ms` | the canvas callback's `prepare` (uploads and the frame's draws) |
| `intervals` | window: frame intervals (`unstable_dt`), with the count and share over 25 ms |
| `settle_ms`, `settles`, `settle_by_level` | from the end of the frame of the last move to the end of the first complete frame (every visible tile exact, nothing waiting to upload: what the user sees settle); `settle_idle_ms` and `idle_ms` go on to the window's own `settled`, the scheduler idle with the margin of tiles it prefetches around the view; the summaries count only settles begun with the index in use |
| `tiles`, `failed`, `scene_failed`, `failed_scenes`, `renderer_errors` | scenes made, tiles failed, polygons that failed to tessellate (most in a frame), scenes too big for the GPU share, device errors |
| `peak_live_heap` | the counting allocator's peak (`--features count-heap`, `RECTILIS_COUNT_HEAP=1`), the figure `--memory-budget` bounds |
| `threads` | the build's pool, the prepass pool, the most tile workers the scheduler asked for |
| `callback_frames`, `nonblank_px` | canvas callbacks that ran, and the non-background pixels of settled views read back |
| `surface_skipped`, `surface_skipped_warmup` | window: frames the system gave no surface to present to, and those of them while the window opened; one after that, or no interval counted, makes the run's `ok` false |
| `trace` | with `--bench-trace` (the cold and close runs): every frame that drew something different from the one before |

**Recording a run (`--record DIR`).** Headless, `--record DIR` also writes the run as pictures:
after each frame the whole window (menus, panels and canvas, as drawn) is read back, and a frame
that differs from the one before it is written to `DIR` as a PNG (`000000.png`, `000001.png`, ...).
`DIR/frames.json` gives each picture its `frame` (the run's frame, counting from 0) and `ms`, the
end of that frame's GPU work on the report's timeline (from the open), with `size` and
`frames_drawn`; a frame that drew nothing new is counted but not written, so the pictures held for
the time to the next `ms` rebuild the run at the speed it ran (`scripts/readme-anim.sh` does
this). `DIR` must be new or empty, and `--record` cannot be given with `--bench-window`; both
are refused before the run (exit 1). A recording that cannot be finished (a picture or the
manifest that cannot be written) exits 3 after the report is written.

What recording does to the figures. The readback is taken after a frame's own timings, so
`frame_ms` and `gpu_ms` leave it out, and the PNGs are encoded on three threads of their own. It
still costs time on the clock: each frame waits for its copy (about 1 to 3 ms at 1280 x 800 on an
M-series laptop, `record.readback_ms` in the report), a frame whose work and readback pass 1/60 s
runs late, so a move over N frames can take longer than N/60 s, and every wall-clock figure
(the timeline, settles) includes the readbacks of the frames it spans. The encoders compete with
the tile workers for cores, and a frame waits when 24 pictures are already queued
(`record.wait_ms`). So a recorded run is a picture of the run, not a measurement: take timings
from a run without `--record`.

**Window runs need an unlocked screen.** eframe asks for the canvas's work before it asks the system
for the window's surface, and when there is none (the window occluded, the screen locked) it drops the
frame: the work is never submitted, nothing waits for the display, and frames come back in under a
millisecond while nothing is drawn. That is what the first M3 measurements saw (0.14 to 0.21 ms a frame, the callback
having run every time). The window run therefore counts those frames (`surface_skipped`), leaves them
out of the intervals, reads every settled view back (the frame after a readback or a snap is left out
too), and reports `ok: false` when a frame after the window opened had no surface or no interval was
counted; `view.sh` then gives it no row, nor when the fitted view reads back blank, and does not start
one while macOS reports the screen locked. To run only the windowed sweep later:
`bench/view.sh FILE --window --no-cold --no-warm --no-close`.

## Reading the results

Synthetic rows are labelled `synthetic? yes`. They exercise size and fragmentation; they say
nothing about the structure of real chips (hierarchy depth, array use, density), so quote them
as synthetic.

### 10 GB files with `S_BOUNDING_BOX` (`-bbox`)

`hier-10g-bbox.oas` and `flat-10g-bbox.oas` in `<fixtures directory>/large-m3/` are the M3 10 GB
files rewritten so every cell carries `S_BOUNDING_BOX` (synthetic; `RECTILIS_SYNTHETIC` is carried over).
Command, per file: `rectilis rewrite --strict --bounding-boxes <name>-10g.oas -o <name>-10g-bbox.oas`,
then `rectilis index <name>-10g-bbox.oas`. The rewrite first rebuilds the input's stale v4 index as v5, so
the originals' indexes were replaced and the originals themselves are unchanged.

| File | Size before | Size after | Rewrite (incl. input index build) | Output index build |
| ---- | ----------- | ---------- | --------------------------------- | ------------------ |
| hierarchical | 10,738,215,797 | 10,738,233,427 (+17,630) | 2,686 s, footprint 1.36 GB | 1,157 s, footprint 1.38 GB |
| flat | 10,847,115,181 | 10,847,115,235 (+54) | 2,846 s, footprint 0.09 GB | 1,680 s, footprint 0.09 GB |

Times are on a busy machine (other builds ran alongside). Maximum RSS is 8.9 to 10.9 GB because of
the mapped source; the footprint column is the process's own memory. Output indexes are 14,856,564,192
and 10,306,857,496 bytes.
