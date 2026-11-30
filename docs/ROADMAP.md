# rectilis roadmap

Living document. Started 2026-10-24 at the owner's request so that the long-range intent is
written down and not carried in anyone's head. The architecture decisions in `docs/adr/` and the
code are the authority on *how* things are built; this file is the authority on *what comes after
and in what order*.

How to maintain it: every change is dated; items move between horizons, they are not deleted;
each item carries a status (`idea`, `decided`, `designed`, `building`, `done`, `dropped`) and,
where it matters, the legal check it needs before work starts. The order within a horizon is the
owner's to set.

What this page does not carry: the decisions the owner has not yet made, and the dated record of
how each item reached the state written here. Both are kept in the owner's notes, outside this
repository. What is published is the intent and the measured state of it, which is what a reader
of the engine needs; an item here that says a decision is pending says so without naming the
options being weighed.

## 1. The scope

rectilis is for *inspecting, comparing, measuring and analysing* layout data, with the flexibility
the current era expects: data-analysis friendly (results are tables you can put in a notebook),
agent friendly (every capability is a tool with a schema, callable without a GUI), and modular (one
engine, many clients, each replaceable).

A capability is done when it works, is tested and is in `main` (2026-11-08). The axes the engine is
measured on are time, peak memory, the size of file it still works on, and how callable it is; a
figure is recorded whenever one is taken, and it is not a condition a capability has to meet
before it counts as built. From 2026-10-26 to 2026-11-08 this file made a measured figure the
definition of done instead, and that rule was dropped because the figure was never available at
the moment the work was finished, so this file described a smaller engine than the one in `main`.

What stays out: editing layouts, copying any other tool's rule language or file formats beyond
what public documentation describes, porting code from any other layout tool, and any product
that needs layout data uploaded. Clean-room from public specifications always.

The one-line product idea has not changed: a layout query engine over a persisted on-disk index,
where every feature, from the viewer to diff to density to a SQL front end, is a client asking the
same index questions. Every item below has to be expressible as such a client, or it does not
belong here.

## 2. Principles every item must satisfy

1. **Index first.** No feature loads a whole file into memory. Work is tiled over the index,
   bounded by `--memory-budget`, and runs on 10 GB files on a laptop. A feature that cannot be
   tiled is redesigned, not exempted.
2. **Checkable.** Every geometric result is checked against a second, independent computation
   and has a fixture in the test suite. Fast and silently wrong is failure.
3. **One engine, many clients.** The engine crates (`rectilis-core`, `rectilis-index`,
   `rectilis-query`, the readers and writers) expose a public query API behind a fence; the CLI,
   viewer, Python wheel, WASM viewer and SQL extension are clients and never reach
   past it. A new client must need no engine change to exist.
4. **Tables out, not text.** Any result with more than one row (stats, diff findings, density,
   markers, patterns) is produced as a table with a published schema: JSON for small results,
   Apache Arrow IPC or Parquet for large ones. Human text is a rendering of the table, never the
   other way round.
5. **Agent callable.** Every capability is reachable as a CLI subcommand with `--json` and a
   published JSON Schema, and as a library call, with the same names and the same arguments.
   Exit codes, error objects and progress are uniform across them. An agent with a shell calls
   the command line, and `--help` is what teaches it; there is no MCP server, because its tool
   descriptions sit in an agent's context on every turn while `--help` costs only when read.
6. **Headless and deterministic.** Results do not depend on thread count, machine or window
   size, so a CI run and a desktop run agree byte for byte where the design says they should.
7. **Open standards over invented ones.** Arrow/Parquet for tables, GeoParquet/WKB where shapes
   leave the engine, OpenAPI for any HTTP surface, WASM for the browser, SQL via
   PostgreSQL. A proprietary format or protocol is accepted only when no standard does the job,
   and the choice is re-verified as current before adoption.
8. **Memory wall as the measure.** Each horizon ends with benchmark rows (time and peak memory on
   the 10 GB files), taken by `bench/run.sh` and kept in the owner's notes outside this repository;
   what a run writes here goes to `bench/out/`, which is not committed.
9. **Nothing here is shaped by another product.** Formats, keys, panels, flags, names and rule
   languages are designed in this repository or taken from a published standard (principle 7);
   no source is read for porting and nothing is copied. This is a red line in `CONTRIBUTING.md`
   and it is unconditional. Until 2026-11-08 a second rule sat beside it, requiring a measured
   figure before a capability could be called done; §1 says why it was dropped and what replaced
   it.

## 3. Capability map

What the engine can do, by capability, and the horizon each belongs to. Status is as of
2026-10-26; the rows marked C (viewer baseline) or S (sharing) in the horizon column were added
on 2026-11-23 and are placed by section 8.

| Capability | rectilis status | Horizon |
|---|---|---|
| Read GDSII and OASIS (strict, CBLOCK, gzip), verified | done (M1) | H0 |
| Persisted spatial index; open a 10 GB file in seconds | done (M2) | H0 |
| Stats, clip, layer filter, strict rewrite, headless PNG render | done (M2); `stats` reached the libraries on 2026-11-03. On 2026-11-28 the work of `clip`, `filter` and `rewrite` and the layout writer moved into the engine (`rectilis_index::layout_ops`), and `rectilis apply` runs a recipe that Python (`rectilis.apply`) and C (`rectilis_apply`) run too, which is how `filter` and a clip reach the libraries; `rewrite` and `render` are still the command line's alone | H0 |
| Desktop viewer: pan, zoom, layers, cell tree, ruler, layer styles | done (M3), G3 performance gate open | H0 |
| Layout versus layout (LVL): hierarchy-aware XOR with area, CI exit code | partly: `rectilis diff` gives the per-layer difference by area with an exit code, a sliver rule and the geometry written out, walking the die in regions and comparing only the regions the two hierarchies do not already agree on, and reports per layer what it could not compare; measured on two revisions of a real design on 2026-11-03, where the comparison itself holds 38 MiB of a 53 MB pair; no finding ids, no PNG, and no figure against a reference tool | H1 |
| Python wheel over the query API | exists (2026-10-28, M5): `rectilis-py`, one abi3 wheel for 3.9 up, docstrings gated, and a streaming `shapes` iterator that holds a square of the region rather than the answer (2026-10-29); no Arrow tables yet | H1 |
| C ABI and C++ header over the query API (static and shared library) | exists (2026-10-28, M5b): `rectilis-capi`, static and shared, header generated from the source and gated, C++ wrapper by hand; no Arrow stream yet | H1 |
| Hierarchical processing: a cell processed once and reused at every placement | partly: a diff cancels every placement whose cell has the same fingerprint in the same place, down the hierarchy, and compares only the regions the leftovers reach; measured on two revisions of a real design on 2026-11-03, where it saves **nothing**, because a re-hardened block re-places every cell - it pays where a revision leaves part of the hierarchy where it was, which a chip assembly does; a repetition is not yet walked copy by copy, running out of boxes still gives up on the whole area, and it is a property of diff and not yet a general mechanism | H1 |
| Narrowed query API surface: a named set of items the wheel and the C ABI both wrap | partly: the C ABI settles it by being one - what it exposes is the surface, and the storage internals stay behind it, and from 2026-11-03 it is held against the Python one in **both** directions, so neither surface can gain an item the other has not either gained or declined in writing; the Rust crates are still unfenced per item | H1 |
| Density and gradient maps per layer, window or whole die | decided | H2 |
| Results as Arrow/Parquet; DataFrame-first Python API | idea | H2 |
| Marker and result database: import, browse, annotate, waive | decided (review product) | H2 |
| Incremental re-index after a local edit, instead of a full rebuild | gap: an index is built once and a stale one is rebuilt whole | H2 |
| Browser viewer (WASM, WebGPU) running client side | decided | H2 |
| SQL front end (PostgreSQL extension) | decided | H2 |
| Pattern enumeration and clip datasets for DFM and ML | decided | H2 |
| Boolean engine: scanline on Manhattan data, verified by area | exists for rectilinear operands, with clients in the difference and in the geometric operations, and polygon output through `rings`; the octilinear engine is complete through area, perimeter pair, outline, box, clip, the opening the sliver rule needs and the orthogonal transforms (2026-10-30), carried on Python, the C ABI and the C++ header, and `rectilis diff --octilinear` compares with it; a coordinate past 2^60 is refused, because the engine holds twice every one; arbitrary angles stay refused | H1 |
| Geometric operations on that engine: sizing, merge, spacing, width, area and enclosure measurement, named derived layers | partly: sizing, move, orthogonal transform, perimeter, polygon output and the width, spacing and enclosure rules all exist and are exact on **both** engines (the octilinear transform 2026-10-30); merge is a named entry point on the rectilinear one only, the octilinear reaching it through `Or`; a region also splits into its connected pieces, which is what makes one violation one finding rather than one per rectangle of the decomposition (2026-10-30; the octilinear engine 2026-11-01, and both of them on Python, the C ABI and the C++ header 2026-11-02); an area rule exists over the walk rather than over a region, since its answer is a property of a whole shape (2026-10-31); a region also **selects by relation** to another from 2026-11-08 - `interacting`, `overlapping` and `inside`, each with its complement, returning whole pieces rather than an overlap, which is what a derived layer is actually made of and the one thing an engine that only intersects areas cannot express; the touching test is exact rather than approximate, since coordinates are integers and two pieces are either at distance zero or at least one unit apart; on the rectilinear engine, Python and the C and C++ surfaces, and **not yet on the octilinear one**, where that argument does not carry; edge pairs and named derived layers do not | H3 |
| Scripted geometric checks (DRC-class) in Python and SQL, not a proprietary deck language | partly: the width, spacing and enclosure rules exist as exact operations on a region (2026-10-28, owner lifted the year-one non-goal), and a spacing rule now reports **findings** - one row per connected violation, carrying the piece's rings and serialising as one JSON object, judged on the window grown by the rule so the query window never stands in for geometry (2026-10-30); a **walk over an index** exists with it (2026-10-31): region by region with a halo of the rule, a violation crossing a cut fused so that it is reported once and whole, and `rectilis check` over it with JSON Lines findings and exit 4 for a gate, carrying six single-measure rules - `--space`, `--width`, `--enclosure`, `--area`, `--enclosed-area` and `--perimeter` (2026-10-31), each with a **reach** beyond which nothing can change its answer: its own distance for the three clearances, its own **area** for the two measured in square units - sound because a connected shape spanning n units holds at least n square units, so one reaching that far past a region keeps the rule - and **half** its own number for the perimeter rule, whose lemma gives two units of boundary for every unit of extent; that makes the region side matter for the area rules in a way it does not for the three clearances, measured at 6 s against 151 s on a real block for the same answer, so a chosen side is never under twice the reach; every one of them is a *minimum* rule, which those lemmas make a property of the method rather than of what was asked for, since read for a maximum they would have a walk know a shape breaks a rule without holding the shape that proves it; **waivers** with stale reporting (2026-10-31), where a findings file is a waiver file with a reason added; and `rectilis compare` of two runs (2026-10-31), which answers what an edit fixed, broke and left alone by matching the two runs' geometry rather than by a row join, the field having no identity for a violation that survives an edit; the checks are on the **Python and C surfaces** as well as the command line (2026-10-31): `Index.check(...)` returning a dict as `diff` does, and `rectilis_check` handing back a findings handle in the pattern `rectilis_region` set, both holding the findings in memory with `limit` as the honest bound where the command line streams them, and the run-to-run comparison joined them on 2026-11-03 as `rectilis.compare`, `rectilis_findings_compare` and `Findings::compare`, taking two runs held in memory where the command reads two stored files; no deck, and no **two-layer spacing (external separation) rule**, which research on 2026-10-31 found to be the missing rule rather than another single-measure one, and no edge pairs - what the metric is has been settled and is the projection convention, and the edge pair is now known to come with that rule rather than after it, being the only representation its zero-distance case has | H3 |
| Multi-version compare (N revisions of a layout as a time series) | idea | H3 |
| Cell fingerprinting: same geometry under different names across files and libraries | partly: a name-independent fingerprint per cell over its whole subtree exists, brought forward because hierarchy skipping needs it and now carrying it; not orientation-independent, and nothing compares libraries with it yet | H3 |
| Metrology contour overlay and edge placement error | decided, patent review first | H3 |
| Hierarchy manipulation: flatten to a depth, promote a cell, rebuild a hierarchy | partly, 2026-11-28: a recipe flattens to a depth, renames cells, prunes them, maps layers, turns and scales a whole layout with its hierarchy kept, clips to boxes and merges files, a name two inputs share settled by content; promoting a cell and rebuilding a hierarchy are not there | H3 |
| Curvilinear and very-high-vertex-count shapes at scale | idea | H3 |
| Text and label analytics (pin, net and label coverage, label diff) | idea | H2 |
| GDSII and OASIS writers for general use (not just clip and rewrite) | idea; only when a feature needs it | H3 |
| Netlist-aware features (LVS, connectivity) | out of scope for now, see §7 | — |
| Viewer: select a shape or placement and inspect it (layer, cell path, box, area, properties); highlight every placement of a cell | gap (2026-11-23): the viewer has no selection | C |
| Viewer: go to a coordinate, a box, a cell or a text label | done (2026-11-25): the Go to field and `rectilis view --at` read the same text through `rectilis_index::locate`, and from 2026-11-25 so do `Index.locate` in Python and `rectilis_locate` in C, each place with the window it is shown in | C |
| Saved views: bookmarks and sessions | gap: nothing of the view is serialised | S |
| A shareable view: one small document and link that reopens the same view in the viewer, in `render` and for an agent, with no geometry travelling | idea (2026-11-23), see section 8 | S |
| Findings in the viewer: list, filter, jump to, draw, heatmap | gap: findings exist as JSON Lines and the viewer cannot show them | C, S |
| Overlay a second layout, or the difference, in the view | done (2026-11-25): `rectilis-view --against` (or File > Compare against) opens a second layout, `B` shows either at the same place in the same layer colours, and the difference of the window is drawn over both in the findings colour, computed off the UI thread by the walk `diff` makes, bounded by a quarter of the queries share and cancelled when the window moves, with a window over that bound said to be too large rather than drawn in part; the view document carries the second file (`against`), `rectilis view --against` writes it and `render --view` draws the difference; `diff --findings` writes it as findings the panel, `render --annotate` and `compare` read; the two are not drawn at once, one over the other | C |
| Labels drawn, element properties shown | gap | C |
| Editing, PCells | never (viewer, not editor) | — |

## 4. Horizons

### H0: done or in close-out (2026-10-24)

M1 readers, M2 index and CLI, M3 desktop viewer. Open items: Phase 2 minors, Phase 3
verification, the G3 decision, the Windows run, and the decisions that come before a release.

### H1: compare and expose (M4, M5)

The strongest documented pain and the two interfaces that let others build on the engine.

- **M4 diff (LVL)**: hierarchy-aware first (identical cells skipped, one
  edited cell placed a million times reported once), tiled flat XOR only where hierarchy
  differs, sliver tolerance, label and name ignore options, JSON summary, pass/fail exit code,
  PNG of the largest differences, optional OASIS of the difference geometry.
  Additions from this roadmap: findings carry stable ids (hash of layer, cell path and
  normalised geometry) so a finding can be waived and recognised again in the next run; the
  findings table is also emitted as Arrow so H2's review product needs no new format.
  **Both superseded 2026-10-30, by research rather than by preference.** An id stable across runs is
  not how this is done: an edit shifts the geometry a hash is taken over, so the id changes for a
  violation the engineer would call the same one. The procedure is a geometric comparison of two
  runs, which needs no id at all. And the Arrow fast path was shelved the same day after measuring
  the corpus: the row counts it pays for do not occur, and a frozen-ABI adapter costs more than the
  JSON Lines file it would replace. Neither item vanishes from the record - both were tried, and
  what disproved them is written down.
- **Boolean engine** (needed by M4): scanline on Manhattan data with a general fallback, verified by
  area against an independent computation, not by vertex lists. Built as a
  tile-local operation so H3 can reuse it for sizing and checks.
  The fallback was scoped on 2026-10-28 and comes next, **before M5 freezes the query API**, because
  it changes four things a client can already see and the freeze would land on the wrong ones.
  Scope: octilinear operands - edges at multiples of forty-five degrees - and nothing else; an
  arbitrary angle is still refused, since that is curvilinear data and has its own row. Every
  crossing of two diagonal edges with integer endpoints lands on a half-integer, so every
  coordinate is doubled and the arithmetic stays exact; nothing is snapped, because an engine that
  rounds cannot be checked against a second computation, only compared with one.
  What a client sees change, all four of which are why the order matters: the rectangles a region
  is held as become trapezoids with vertical sides; its area stays an exact integer but counts in
  eighths of a square database unit; its perimeter stops being one number, since an octilinear
  boundary is `a + b * sqrt(2)` and the pair is unique, so it is returned as a pair and the single
  number is the caller's to take; and its rings come back in doubled units, because a vertex where
  two diagonals cross is not on the database grid at all.
  The work is not the crossings. It is that a scanline slab currently assumes the covered interval
  is constant across it, which is built into the span type and the six places that consume it.
  Begun on 2026-10-28, as a second sweep beside the rectilinear one rather than a generalisation of
  it: the existing decomposition is what the golden digest and the whole difference corpus are
  built on, and keeping the two apart turns the old engine into an oracle for the new one instead
  of putting its answers at risk. Finished on 2026-10-28 through all four: `boolean_oct` gives an
  exact area in eighths, `perimeter` a pair, `rings` an outline in half units, `bbox_halves` a box
  in the same, and `clipped` cuts a result to a box so a region can be walked in pieces. Python and
  the C ABI carry it, and `rectilis diff --octilinear` is the first client: it reports `area_eighths`
  rather than `area`, so a reader that went looking for the old field finds nothing instead of a
  figure eight times what it meant. Keeping the two engines apart paid for itself four times over -
  area, perimeter, outline and box each agree with the rectilinear engine on rectilinear input -
  and the ring areas add up to the trapezoid areas exactly, by two computations that share no code.
  The opening followed the same night, which is what the sliver rule is built on, and it needed
  something the doubling had been quietly providing: every intercept being even. A sum with a box
  distributes over a union, so growing is each trapezoid summed with the box and unioned, and
  eroding is the complement grown and complemented again - both of which feed a result of the
  engine back in as an operand, and the engine doubles whole units on the way in. Two diagonals of
  opposite slope cross at half the difference of their intercepts, so the crossing is an integer
  only when the two agree in parity; with whole-unit operands every intercept is even, and every
  offset the opening makes is even, so the property survives both steps. An entry that sweeps
  half-unit operands asserts it rather than assuming it.

  What that bought: `rectilis diff --octilinear --sliver` works, and the refusal that stood in for it
  is **gone** rather than kept as a case that cannot arise. The rule keeps its meaning and not its
  appearance - a rectangle wider than the rule comes back exactly as it was, because shrinking and
  growing a box are inverse, while a diamond loses its tips, because they really are thinner than
  the rule.

  What is still not built: writing an octilinear difference as geometry, which would mean halving
  the output file's database unit, so `--out` is refused with `--octilinear`. That is a decision in
  the owner's notes rather than a gap in the engine.
- **Narrow the query API surface** (before M5 freezes it): the dependency fence
  (`crates/rectilis-viewer/tests/fence.rs`) says which crates a client may depend on, not which
  items it may call, so today the query API is every `pub` item of `rectilis-index`, storage
  internals included. A named surface is chosen and the rest moved behind it, with the fence test
  extended to that list. The wheel and the C ABI wrap the same surface, and
  the index format keeps the freedom to change that the README promises it has.
- **Hierarchical processing as a mechanism, not a feature of diff**: M4 skips identical cells and
  reports an edited cell placed a million times once. That is the property the DRC-class tools
  make their main performance claim about, and in M4 it exists only inside diff. The reusable
  form - process a cell once, reuse the result at every placement, fall back to flat where the
  placements overlap - is lifted into the tile operation trait of section 6 so density, patterns
  and H3's checks inherit it rather than each re-deriving it.
- **M5 Python wheel** (`maturin`): open, index, query (streaming iterator), stats, clip, render,
  diff. Results come back as Arrow tables, so `polars` and `pandas` consume them without a copy.
  Target: gdsfactory's difftest can call it.
- **M5b C ABI** (`cbindgen`): a `rectilis-capi` crate exporting the same query API as the wheel
  (open, index state, streaming query over tiles with a callback or an Arrow C Data Interface
  stream, stats, clip, render, diff) as a C header plus static and shared libraries, with a
  thin header-only C++ wrapper (RAII handles, iterators). Same argument definitions as the CLI
  and the wheel, so the three never diverge. Smoke-tested from a C and a C++ program in CI.
- **Depth cut apart from summaries** (ADR 0003, phase 2), in three parts:
  - The reason on the `CellBox`: **done (2026-11-01)**. It changes the `CellBox` interface, which
    is why it went first, before M5 freezes it. Four reasons, not the two the decision named: the
    depth, a cycle, the level of detail, and a preview with no shapes for the cell. The last two
    belong to the skeleton alone, and folding them into the level of detail would have put a wrong
    reason on the box, since a zoom does not open either.
  - The depth cut's own colour in the viewer and `rectilis render`: **done (2026-11-02)**. Each
    renderer gained a second buffer and the tile's colour table a second row past its slots, and
    the viewer's coverage blocks name their buffer with an enum, since one sentinel inside an
    `Option<u32>` cannot carry a third reason. Drawn flat rather than shaded by coverage, and
    outlined however many copies it stands for, for the reasons recorded in the decision's
    consequences.
    No new golden image, and this is a gap rather than a choice: `rectilis render` has no way to ask
    for a depth, so the picture it draws can hold no depth cut, and the raster path is held by unit
    tests alone until the CLI has one (the item below).
  - The cell's name on a depth cut large enough to hold it: **done (2026-11-25)**. The scene
    builder takes a name source, and a depth-cut box that could hold its cell's name carries it as
    a text at its bottom left corner, counted with the labels against the scene's cap; the window
    draws it, in the depth cut's colour, only where the box on screen holds it at the window's
    scale. `rectilis render` draws no text at all, so it draws no names either.
- **The depth on the CLI** (found 2026-11-02): ADR 0003 says the depth is "one number across
  every client" and names the CLI among them, but no command takes one - `query`, `render` and the
  rest always ask for the whole depth. So the viewer can show a depth cut and the CLI cannot
  produce one, which also means no golden image can cover the renderer's depth-cut path. A
  `--depth N` on the commands that run a query would close both. Small, and it adds a user-facing
  option, so where it goes is settled in the owner's notes before it is added.
- **Order inside H1**: M5 wheel and M5b C ABI *before* M4 diff. Both wrap the existing fence and
  are small; shipping them first proves the API is sufficient before the biggest engine feature,
  and gives Python and C++ users something to run now. M4 then adds `diff` to all three surfaces
  at once.
- Benchmark row: diff of two 10 GB revisions (time, peak memory, agreement by area with an
  independent computation); wheel and C ABI overhead against the CLI on `stats` and `render` of a 10 GB index
  (should be process start-up only).

### H2: analyse and review

Turning the index into a dataset and the findings into a workflow.

- **Density and gradient**: per-layer coverage on a grid of any pitch, over a window or the
  die, as a table (x, y, layer, coverage) and as a heatmap PNG; gradient between neighbours;
  min/max windows reported with locations. This is the first "layout as a dataset" feature and
  sets the Arrow conventions.
- **Arrow and Parquet everywhere**: `--format arrow|parquet` on every tabular command; GeoParquet
  (WKB polygons) for shapes inside a window so GIS and DataFrame tooling can read layout
  directly; a documented schema file per table.
- **Analysis cookbook**: notebooks under `docs/analysis/` showing density, diff triage, label
  coverage and pattern mining with `polars` and `duckdb`. If DuckDB's spatial extension proves a
  good fit, a DuckDB extension that reads the index is considered alongside the PostgreSQL one
  (verify currency before choosing).
- **Marker and result database**: import markers from open formats (any tool's result format only from
  its public documentation, legal check per format), store them with diff findings in PostgreSQL/PostGIS or an embedded store, and browse
  them in the viewer (marker list, jump to marker, show marker geometry). Annotate and waive
  with a stable id per finding. This is the review product, built as a library and
  a CLI first and a web server second.
- **Browser viewer**: the M3 rendering compiled to WASM with WebGPU and a WebGL2 fallback,
  entirely client side, reading an index over HTTP range requests from any static host. Same
  codebase as the desktop viewer behind a platform trait, or it is not done.
- **SQL front end**: `pgrx` extension exposing the query API as table functions (shapes in a
  box, instances of a cell, density, diff findings), so a team queries layout with SQL and
  PostGIS without loading geometry into the database.
- **Pattern enumeration**: enumerate unique local patterns (windows of a layer or layer set,
  hashed after canonical orientation) across a die; frequencies, locations and representative
  clips as a table plus a clip dataset for DFM and ML. Sets up H3 fingerprinting.
- **Label analytics**: counts and coverage of texts per layer and cell, label diff between
  revisions, texts that moved off their shape.
- **Incremental re-index**: an index is built once and a stale one is rebuilt whole, which costs
  19 to 37 minutes on a 10 GB file however small the edit was. A revision usually touches a few
  cells, so the build is made to reuse the blocks of every cell whose bytes are unchanged and
  rewrite only the rest. The axis to beat is the one nobody competes on: time from "the file
  changed" to "queries are correct again", against a full rebuild of the same file.
- Benchmark rows: density of a 10 GB file; browser viewer time to first view on a 10 GB index
  over HTTP; incremental re-index of a 10 GB file after a one-cell edit, against the full rebuild.
- **Viewer: open one placement past the depth**: a click on a depth cut opens that placement
  alone, so a deep hierarchy can be followed without raising the depth everywhere (ADR 0003).
- **Viewer: rebindable keys**, so a user can set their own; the defaults stay as ADR 0003 sets
  them.

### H3: measure and check

The geometric check capabilities of the DRC-class tools, exposed as operations rather than as a
rule deck.

- **Geometric operations** on tiles: boolean (and, or, not, xor), sizing (grow, shrink), merge,
  width and space measurement, two-layer spacing with the edge pairs it alone needs, enclosure,
  area and perimeter filters. Each is a
  function from tiles to tiles or to a findings table, composable in Python and SQL. Verified
  by area and count against an independent computation. The perimeter filter exists as a rule on
  all four surfaces (2026-10-31); two-layer spacing is the one piece of this bullet still unbuilt,
  and it waits on a naming decision recorded in the owner's notes, outside this repository.
- **Scripted checks**: a check is a Python function (or a SQL query) over those operations that
  returns a findings table; a set of checks runs headless with the same exit codes and review
  database as diff. No proprietary rule language is invented or imitated; the deliberate
  position is that Python and SQL are the deck. The year-one non-goal (no DRC engine) still
  stands until the owner lifts it at the start of H3.
- **Multi-version compare**: diff across N indexed revisions as a time series; which cells changed
  in which revision, churn per layer, a "blame" view in the viewer (when did this shape last
  change). Builds on stable finding ids and cell fingerprints.
- **Cell fingerprinting**: a canonical geometric hash per cell (orientation and name
  independent) so that identical cells are recognised across files, libraries and revisions.
  Uses: LVL skipping, library deduplication reports, "where else is this cell used" across a
  project. The name-independent half exists (2026-10-28): a fingerprint per cell over its own
  shapes, texts and placements with its children's fingerprints folded in, equal only for the
  same content and conservative the other way. Orientation independence, and the uses beyond LVL
  skipping, are still here.
- **Metrology contour overlay**: load contours (public or customer formats only), align to the
  design, report edge placement error per feature and as a map. Work does not begin until a patent review
  is recorded in the owner's notes, kept outside this repository.
- **Curvilinear at scale**: very-high-vertex-count polygons (curvilinear masks, contours,
  photonics) kept out of memory by streaming vertex runs through the tiles; the current 288 MiB
  per-polygon block limit is the thing to remove.
- **General writers**: only when an H3 feature needs to write geometry it did not read (sizing
  output, pattern clips with changes). Writers stay out of the public API otherwise.
- **Hierarchy manipulation**: flatten to a given depth, promote a cell, rebuild a hierarchy from
  a changed cell set. The engine reads and traverses a hierarchy today but cannot produce one, so
  every operation that returns geometry returns it flat. Needed by the general writers above and
  by any check whose output is a layer; it stays out until one of them needs it, because an
  engine that can rewrite a hierarchy is a short step from the editor this is not.

## 5. The agent-friendly interface, in detail

This is a cross-cutting requirement, not a horizon, and it starts in H1.

- One definition of every command's arguments produces the CLI parser and its `--help`, and the
  Python signature follows the same names. Names and defaults never diverge.
- Every result is a typed object with a published JSON Schema (and an Arrow schema where it is a
  table). Errors are objects with a code, a message and the budget or limit they hit.
- Large results are never inlined: the command writes a file and reports its path, a row count
  and the schema. An agent
  that wants the data reads it with Arrow; one that wants a picture calls `render`.
- `render` serves as the agent's view of the layout: any window, any layers, any size, with a
  JSON side-channel describing what was summarised, so a vision model knows what it is looking
  at. A later `render --annotate` draws the findings of a diff or check on the picture.
- Orientation in two calls: `info --json` gives the format, units and index state, and
  `stats --json` the top cells and their layers.
- Determinism and replay: the same arguments give the same bytes; a session can be recorded as
  the list of calls and replayed, which is also how bugs are reported.
- Bounded: every command respects `--memory-budget` and a wall-clock budget, and says what it
  skipped rather than running out of memory under an agent that asked for too much.
- Offered where agents already look: the command line on the path, a GitHub Action (index,
  diff, render on pull requests), the Python wheel. No hosted service; the engine runs where the data is.

## 6. Modularity, in detail

- Crate layout: engine crates behind the public query API fence; client crates (`rectilis-cli`,
  `rectilis-viewer`, `rectilis-py`, `rectilis-wasm`, `rectilis-pg`) depend only on the
  fence. A check on the fence (already in the test suite for M3) stays in CI.
- Tile operation trait: boolean, density, pattern, fingerprint and checks are all "a function
  over tiles with a merge step". One trait, one scheduler, one memory accounting; a new analysis
  is a new implementation of the trait, not a new pipeline.
- Rendering behind a platform trait so desktop (wgpu) and browser (WebGPU/WebGL2) share the
  scene code.
- Storage of derived results (findings, markers, waivers, density tiles) behind a store trait:
  embedded (for one engineer) and PostgreSQL/PostGIS (for a team). Layout geometry never enters
  either.
- Formats: the index format is versioned and documented in the repository so that an external
  reader could be written; the Arrow schemas are the public contract of the analysis layer.

## 7. Deliberately not on the roadmap

- **LVS and connectivity.** Needs device recognition and netlist comparison; a different product
  and a different oracle. Revisit only if a partner brings a concrete need and public test data.
- **A rule-deck language that resembles any commercial one.** Python and SQL are the deck. (The
  checks themselves are no longer out: the owner lifted the year-one non-goal on 2026-10-28.)
- **Editing and PCells.** Viewer, not editor.
- **Hosted or upload-based anything.** The engine runs where the data is; a browser viewer reads
  an index the user hosts.
- **Reading non-strict or gzip OASIS by region or in parallel.** Held back by a patent reading
  recorded in the owner's notes, kept outside this repository (the patent was named here until
  2026-11-22); the strict-mode offset-table path is the one used.

## 8. Tracks (2026-11-23)

Three tracks, worked in milestones that each land as one pull request with tests and, where a
cost can be measured, a benchmark row. The horizons above stay the authority on what each item
means; this section is the order the work is taken in, and the top of this file says that order is
the owner's to set.

The library side was well ahead of the viewer: the viewer had no selection, no go-to, nothing of a
view saved, and no way to see a finding. The seven rows added to section 3 on 2026-11-23 record
those gaps.

### C: the viewer baseline

What a reviewer expects in the first hour with any viewer, and this viewer did not have. Where an
axis can be named, it is usually the file size the capability still works on at the same memory
budget.

- **C1 Select and inspect.** A click picks the shape or placement under the pointer, through the
  same query the tile scenes use, and a panel shows layer, cell path, box, area and element
  properties. Highlight every placement of the selected cell. Bounded by the query budget, so a
  click on a 10 GB flat cell answers in the same time as one on a small file.
- **C2 Go to.** A coordinate, a box, a cell by name, a text label. Typed in the status bar and
  carried by the view document (S1), so it is the same command for a person and an agent.
- **C3 Labels and properties drawn** where the zoom allows, summarised where it does not, by the
  same rule as shapes. Texts never print over each other: **done (2026-11-25)**, text labels
  first, then cells' names by the size of their box, and a name drawn only where the font's own
  width of it fits its box. What is left out for room is counted, not yet summarised on screen.
- **C4 A second layout in the view**, and the difference of the two drawn in place from the
  `diff` the libraries already run. **Done (2026-11-25)**: both drawn at once, the layout dimmed
  and each piece of the difference in the colour of the side that alone covers it, orange for
  what the second removed and blue for what it added, the same on screen and in `render --view`,
  with the side carried from the library out to `diff --findings`; `D` goes to one layout at a
  time, with `B` between them. The side is not yet drawn by `render --annotate` or listed in the
  findings panel, which read a findings file as a check's.
- **C5 `--depth` on the commands that query** (H1).

### S: sharing

The field shares a layout review as a screenshot, as a saved workspace a colleague opens in the
same tool, or by uploading the file. This engine shares the **view**: a small document, and a
link carrying it, that names the file by its content and holds the cell, box, depth, layer
visibility and styles, rulers and, later, findings and notes. Geometry never travels. The axis to
be ahead on is what travels - a view of a few hundred bytes, never the layout - and that every
client reproduces it exactly.

- **S1 The view document.** A versioned JSON document with a published JSON Schema, written by
  the viewer (save view, copy link), read by the viewer (`--view`), by `rectilis render --view`
  and by the libraries. The file is named by a content fingerprint as well as a path, so a view
  opened against another revision says so instead of silently showing something else. One
  document is also how a bug report, a review comment and an agent's answer point at a place.
- **S2 Bookmarks and sessions** as lists of view documents.
- **S3 Findings and notes on a view**: the findings of `check`, `diff` and `compare` drawn and
  browsed in the viewer (the C-track gap above), and short notes pinned to a box, held in the
  embedded store of section 6 so the PostgreSQL store can hold the same thing for a team.
- **S4 The intranet index server**: an index built once on a machine inside the team's network
  and opened by everyone, read over HTTP range requests, so a view link opens in seconds on
  every desk. The customer's own server only; principle 7 and section 7 rule out a hosted one.
- **S5 The browser viewer opening the same link** (H2), with nothing to install.

### A: agent-friendly

Section 5 is the requirement. This track is the order of building it.

- **A2 Views as the agent's eyes and pointer**: `render` takes a view document, and every
  command that returns a place returns one, so an agent hands an engineer a link to open and an
  engineer hands an agent a view to render and query. This is where the two tracks meet. The
  libraries' half: **done (2026-11-25)**. Python and C read and write a view and a list of views
  as the command line does, byte for byte, go to a typed place with every candidate, and make a
  view of any box another call returns, framed as the viewer frames a finding (`Index.view(box,
  frame=True)`, `rectilis_view_of`), so a finding, a placement and a label each become a view
  with no call of their own. Still open: drawing a view from the libraries, which return no
  image.
- **A3 One error object and one exit-code table** across the CLI, Python and C, with the
  budget or limit that was hit.
- **A4 Replay**: a session recorded as its list of calls and replayed byte for byte. **Done for
  the command line (2026-11-25)**: `RECTILIS_RECORD` appends every call to a session, one JSON
  line with its arguments, folder and what it read, printed and wrote named by content, and
  `rectilis replay` runs the calls again in a fresh folder, reporting the first that did not
  reproduce and an input that changed as that (`docs/replay.md`). A report's timings, the
  process's memory and where the index is kept are not compared, and each call says which it
  left out. Still open: recording a viewer session, and the libraries' calls, which have no
  arguments as typed to record.

### The order

S1 first, because C2, S2, S3 and A2 all need the view document and its schema is an interface
that is cheaper to settle before anything depends on it. Then A3, C1, S3 with `render --annotate`,
C2 and C3, C4, S2. S4 and S5 follow the browser viewer of H2.
