# rectilis

A layout engine and viewer for GDSII and OASIS chip designs, built for very large ones. Open, view,
measure, check, compare and transform layouts from the command line, Rust, Python or C. A layout
is never loaded whole into memory: a 10 GB strict OASIS file with cell bounding boxes opens in the
viewer with its outline drawn in 44 ms.

![One layout at three scales, each drawn by rectilis render: the whole 40.6 mm die, 1.5 mm of its core, and 20 µm of standard cells](docs/media/hero.png)

One file at three scales: a 1 GiB system on chip that this repository generates (`gen-soc`, from a
seeded random generator, no real design in it), drawn by `rectilis render` as the whole die,
1.5 mm of its core and 20 µm of standard cells.

- **View** - a GPU desktop viewer with hierarchy navigation, layer styles, select and inspect, go to,
  text labels, bookmarks, and a second layout overlaid with the difference drawn in place.
  [docs/viewer.md](docs/viewer.md)
- **Measure and check** - width and gap at a point, a ruler that snaps to vertices and edges, and
  width, spacing, enclosure, area and perimeter rules; findings are drawn over renders, and
  imported and exported. [docs/cli.md](docs/cli.md)
- **Compare** - `diff` gives what two layouts do not share, and `compare` what an edit fixed and
  what it broke. [docs/cli.md](docs/cli.md)
- **Transform** - `clip`, `filter`, `rewrite` and `apply`, and region operations - booleans,
  sizing, width and gap tests, selection by contact, turns and mirrors, on rectilinear and
  45-degree shapes - with 36 figures drawn by running them. Reads GDSII and OASIS; writes GDSII and
  strict-mode OASIS. [docs/gallery.md](docs/gallery.md)
- **Automate** - the same engine from [Rust](docs/api.md), [Python](docs/python.md) and
  [C and C++](docs/c-api.md); a command line with JSON output and [one table of exit
  codes](docs/errors.md); and [recorded sessions](docs/replay.md) that replay to the same bytes.

![Zooming from the whole die to standard cells, each frame one render from the index](docs/media/zoom.gif)

The same file from the whole die down to a window 8 µm across, a scale of about 8,000 to one. Each
of the 48 frames is its own run of `rectilis render` on the file's index: nothing is loaded before
it and nothing is kept between runs. This shows how far down one index reaches, not how fast it
does so - the viewer cannot yet record its own frames, and the speed is in the table below.

| 44 ms | under 340 MiB | 0.6 to 2.0 s |
| :---: | :---: | :---: |
| to the first outline of a 10.7 GB file, opened cold | peak live heap while viewing it, with a 2 GiB budget | to the whole die complete, opened warm |

Those are headless viewer runs on two synthetic 10 GB files on one ten-thread laptop;
[Measured](#measured) below has the table, the conditions and what is not met.

## Quickstart

Put `rectilis` on your path:

```
cargo install --path crates/rectilis-cli
```

Or build it in place, where it lands at `target/release/rectilis` and is not on your path:

```
cargo build --release -p rectilis-cli
```

There are no prebuilt binaries and nothing is published to a registry yet, so a Rust toolchain
(1.99 or newer, which `Cargo.toml` states) is needed either way. The Python wheel is built from the repository too; see
[docs/python.md](docs/python.md).

Describe a file without indexing it. This is what to run first on a 10 GB file.

```
rectilis info chip.oas
```

Build the index. Once per file; every command after it starts in seconds.

```
rectilis index chip.oas
```

Draw a window as a PNG. What is smaller than a few pixels is summarised and never read, so a
zoomed-out window of a dense layout stays fast.

```
rectilis render chip.oas --box 0,0,200000,200000 --png window.png --width 2048
```

Compare two revisions. Exit 4 means they differ, so this is what a gate in continuous integration
reads; `--json` gives the area each layer differs by.

```
rectilis diff before.oas after.oas --json
```

Check a layout against geometric rules - clearance, width, and how far one layer must sit inside
another. One finding per violation, whatever shape it is, with the piece's own outline; exit 4
means a rule is broken, which a gate reads the same way.

```
rectilis check chip.oas --space 1/0:50 --width 1/0:60 --findings drc.jsonl
```

Compare two of those runs and the answer is what the edit between them did: this violation is
gone, this one is new, this one was worked on and is still broken. The matching is geometric, so
it needs no identity for a violation - which this field does not have - and exit 4 means the later
run introduced something.

```
rectilis compare before.jsonl after.jsonl --json
```

Coordinates are database units. Every command, option and exit code is in
[docs/cli.md](docs/cli.md).

## What it is, and what it is not

- A query engine over a persisted on-disk index, one per layout, built once and never edited. The
  viewer, `rectilis render`, and `clip`, `filter`, `stats` and `diff` are all clients of that same
  index.
- Reads GDSII and OASIS, strict or not, with or without CBLOCKs. Writes strict-mode OASIS and
  GDSII.
- Not an editor. Nothing is written back to the layout; `clip`, `filter` and `rewrite` write new
  files.
- It never uploads layout data. It reads the file it is given, keeps the index beside it, and
  sends nothing anywhere.
- Pre-release, and scoped as such: the file formats, APIs and crate layout will change, and the
  index format carries no compatibility promise before 1.0 (an index of another version is
  rebuilt, never read). What it refuses, what it drops and where the specifications leave room
  for readers to differ are set out in [docs/limits.md](docs/limits.md).

## Viewer

`rectilis-view` is a desktop viewer for very large layouts, built on the same index as the CLI. It
looks into a placement and back out, hides cells, opens any depth of the hierarchy, and draws each
layer in the fill, stipple and outline of a layer properties file. A click selects a shape or a
placement and the Inspect panel gives its cell, its path from the top, its box and its area; `W`
measures the width or gap at the pointer and the ruler snaps to the nearest vertex or edge. It
lists and walks the findings of `rectilis check`, keeps bookmarks, saves and opens view documents
to send someone a place, and with `--against` draws the difference of a second layout over the
first.

```
cargo run --release -p rectilis-viewer --bin rectilis-view -- FILE [--memory-budget BYTES]
```

On a cold open it shows a preview at once and builds the index in the background; on a warm open
the full view comes straight away. Drag to pan, scroll to zoom, `F` fits the top cell, `0`-`9` set
the depth, and `?` lists every key and mouse gesture. macOS and Linux are tested; Windows
type-checks but has not been run. [docs/viewer.md](docs/viewer.md) has the rest.

## Where to read more

- [docs/gallery.md](docs/gallery.md) — every geometry operation, drawn by running it: the
  shape that went in, the shape that came back, and what the same call measured.
- [docs/cli.md](docs/cli.md) — every command, global option and exit code.
- [docs/c-api.md](docs/c-api.md) — the C ABI and the C++ header: what they cover and what the boundary keeps.
- [docs/python.md](docs/python.md) — the Python extension: installing it, using it, and what bounds the memory.
- [docs/api.md](docs/api.md) — the Rust reference, generated from the source: which crate to open,
  and the one command that builds it.
- [docs/index-file.md](docs/index-file.md) — where the index lives, what it holds, the disk a build needs.
- [docs/limits.md](docs/limits.md) — limits, caveats, and where the specifications leave room.
- [docs/viewer.md](docs/viewer.md) — the viewer's controls, memory split and platforms.
- [bench/README.md](bench/README.md) — what each measurement means and how to reproduce it. The rows it produces go to `bench/out/`, which is not committed.
- [docs/ROADMAP.md](docs/ROADMAP.md) — what is intended next, and the principles it is held to.
- [GLOSSARY.md](GLOSSARY.md) — the domain language used in the code, the docs and these pages.
- [PROVENANCE.md](PROVENANCE.md) — where the specifications and test data come from.
- [CONTRIBUTING.md](CONTRIBUTING.md) — the clean-room rules, the checks and the fuzz targets.
- [FIXTURES.md](FIXTURES.md) — test-data licensing.

Every page above is also one book: `scripts/build-docs.sh` writes `target/docs-site`, the prose
with the generated reference beside it under `api/`, and fails on a link in it that reaches
nothing. It publishes nothing — the site is a directory, and where it is served from is a separate
decision.

## Measured

What this project claims is the first three rows: they are ratios and memory, and they hold
whatever hardware the run is on. The times below them are one ten-thread laptop's, kept as a
record of a run rather than as a figure another machine would reproduce - [bench/](bench/) holds
the harness, so the way to learn what this costs on your hardware is to measure it there.

Both designs are synthetic: `gen-large` writes them as a grid of shifted copies of an
open-source design's top cell (the Caravel user project example, Apache-2.0; see
[FIXTURES.md](FIXTURES.md)), every polygon edge split into pieces, to the size and fragmentation of
post-OPC data, not its structure. The index rows
are `rectilis index` on `hier-10g.oas` (10,738,215,797 bytes) and `flat-10g.oas` (10,847,115,181);
the viewer rows are headless runs on the `-bbox` variants of the same two designs
(10,738,233,427 and 10,847,115,235 bytes) at a 2 GiB memory budget, on a canvas of 1140 to
1175 x 950 px. [bench/README.md](bench/README.md) says how to reproduce each measurement.

|                                   | hierarchical, 10.7 GB                 | flat, 10.8 GB                     |
| --------------------------------- | ------------------------------------- | --------------------------------- |
| The design                        | 2,830 cells, 1,350,429,696 instances  | one cell                          |
| Index size                        | 1.384 x the source                    | 0.950 x the source                |
| Peak live heap in the viewer      | 269 MiB cold, 303 to 312 MiB warm     | 104 MiB cold, 325 to 331 MiB warm |
| First top-cell outline, cold open | 44 ms                                 | 43 ms                             |
| Content past the outline, cold    | top cells decoded, 1.07 s             | first density coverage, 12.58 s   |
| Whole die complete, warm open     | 1.98 s (median of three)              | 0.60 s                            |
| One-off index build               | 1,142 s, 1,333 MiB footprint          | 2,204 s, 91 MiB                   |

The outlines come from the strict-OASIS name tables alone, which needs a file written with
`S_BOUNDING_BOX` — what the `-bbox` variants are. Without it, outlines and shapes appear as cells
are scanned and decoded instead. The index build is the slow part and happens once: 19 minutes
(hierarchical) and 37 minutes (flat) for `rectilis index`, or 30 to 40 minutes when the viewer
builds it in the background, where it has half the memory budget. A build needs 14.9 GB
(hierarchical) or 14.2 GB (flat) of working disk beside the source. Every open after it is a warm
open. At a 1 GiB budget the 1 GiB hierarchical file opens cold in 110 MiB.

Three of the viewer's own frame-time targets are not met, and are kept as measured. Headless frame p99 is 17.2
to 17.8 ms against a 16.7 ms target on the hierarchical design (the flat one meets it); the
per-frame maximum goes past its 50 ms target on both (150.6 ms hierarchical, 74.3 ms flat, one run
of three on each); and per-level settle p95 goes past 1 s at 11 of 15 levels on both. These are
open: no fix for any of them is claimed, and the numbers above are the ones a user meets today.

## Licence

Licensed under either of MIT ([LICENSE-MIT](LICENSE-MIT)) or Apache-2.0
([LICENSE-APACHE](LICENSE-APACHE)), at your option.

## Trademarks

OASIS® is a registered trademark of Thomas Grebinski, licensed to SEMI, which publishes the
OASIS specification as SEMI P39. GDSII began as Calma's GDS II stream format. Both names are used
here only to say which file formats this software reads and writes. No affiliation with, or
endorsement by, any holder of these marks is implied.
