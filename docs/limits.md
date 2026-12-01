# Limits and spec corners

What rectilis refuses, what it drops, and where the GDSII and OASIS specifications leave room for
readers to differ. Read it before relying on an output; the [README](../README.md) states the
scope these limits sit inside.

## Limits and caveats

- **Gzip.** A gzip-wrapped file, GDSII or OASIS, has no random access and is inflated whole, so `index`
  and `rewrite` refuse one whose compressed size is over `memory-budget / 8` (256 MiB at the
  default budget) and say so, naming `gunzip` as the way out. `rectilis info` warns about it.
  Inflation is also capped by a ratio against the compressed size, so a decompression bomb is
  refused. `index` also refuses a file that would inflate to more than `memory-budget / 8` (at
  least 1 MiB), whatever its compressed size, and names that figure: the inflated bytes are
  held for the whole build, beside the tiling queues.
- **Memory of an index build.** `--memory-budget` governs the live heap of the build in three
  parts. The per-cell and per-name tables (a record for every cell, the cell and label names,
  the name tables of an OASIS file, the layer counts) may take three quarters of it, charged as
  they are made from a measured per-cell estimate: about 0.8 KiB for an empty cell, about 1.4 KiB
  for a cell with a few shapes and layers, about 2 KiB for a strict OASIS cell (whose name
  tables are kept), and about 120 bytes for each distinct label of a tiled cell. A layout whose
  tables do not fit is refused before the scan where its size is known up front (GDSII, strict
  OASIS) with a usage error that names the need and the budget that would hold it.
  Whether a build is refused does not depend on `--threads`: the label sets of the cells being
  scanned are held by the workers at once, and a worker whose set would not fit beside the others
  waits; a build is refused only when the kept charges and the biggest set of one untiled cell
  do not fit together, and a refusal found while the scan runs says "more than" the limit and
  suggests twice the budget. The charged
  estimate was within 25% of the measured heap peak on layouts of 300,000 and 2,000,000 cells
  and of 3,000,000 labels. The rest is shared: tiling takes half of what the tables leave, and
  one cell's instances (3 quarters of the budget, less the tables) are encoded while the tables
  stay. Not charged: what the allocator keeps after a free, the bookkeeping of the mapped
  source, the reader and encoder buffers of each thread (the DEFLATE state of 300 KiB per
  thread, a spill block of about 256 KiB per reader) and the small windows in which cells of a
  few placements are encoded together (8 MiB at most). A library caller with a budget under
  22 MiB gets a floor of 16 MiB for the tables, so that small layouts still build.
- **Replacing a layout in place.** `rectilis` maps the layout and the index into memory. If another
  process overwrites or truncates a layout in place while `rectilis` reads it, `rectilis` can be killed
  (SIGBUS on Linux and macOS). Write to a new name and rename it over the old one; that is safe,
  and the next run notices the new file.
- **Windows.** Windows refuses to truncate a file another process has mapped, or to rename over
  it, so an index, output or layout that is open elsewhere cannot be replaced, in place or by
  rename. That includes a layout the viewer has open ([viewer.md](viewer.md)). Close the other
  reader first, or rename the open file aside, which Windows allows.
- **What `clip` and `filter` drop.** Properties carry over on every element, cell and file
  they copy, but not all of them: GDSII has no place for a cell's or the file's properties, nor
  for an element property other than a numbered attribute (`S_GDS_PROPERTY`); the file's standard
  properties (`S_`) describe the whole input and are not true of a part; and the shapes and
  instances `clip` cuts or flattens into its top cell come from queries that carry none. Each such
  property is counted in `dropped.properties`; in `clip`, for now, that count is of the top cell's
  own elements only, whether or not they were written. Name-table and LAYERNAME properties are not kept by
  the index at all. Also dropped: text orientation and presentation, GDSII NODE elements, XNAME and
  XELEMENT records, and the absolute magnification and angle flags (the transform is applied with
  them read as relative). Paths are written as their outlines, so a path becomes a polygon, round
  ends included; `dropped.text_orientation` is `true`. Cells are written as stored in the index,
  so `filter` lists a cell's instances in index order, not file order.
- **What `rewrite` drops.** XNAME and XELEMENT records, properties of the name tables other
  than CELLNAME and of LAYERNAME, and GDSII NODE elements with their properties. Element, cell
  and file properties and layer names carry over; a GDSII property is written as the standard
  `S_GDS_PROPERTY`. `rewrite` counts what it dropped in
  `dropped.*` of its report.
- **Ghost cells and defects.** A cell the layout references but never defines (a ghost cell) is
  reported by `index`. `filter` keeps references to it as written and leaves it undefined in
  the output; `clip` drops top-level instances of it and keeps the references inside cells it
  copies. A layout that defines one cell name twice, or whose cells reference each other in a
  cycle, cannot be indexed.

## Where the specifications leave room

- **Absolute magnification and angle flags** of a GDSII reference: `rectilis-gds` follows the
  manual and applies them as absolute; the index, `clip`, `filter` and the OASIS conversion read
  them as relative, as widely used readers do, so a file shows the same here as elsewhere.
- **A cell placed at an angle off the right angles, or magnified, across a clip box** is
  flattened and cut by `rectilis clip`, not kept whole.
- **A file that defines one cell name twice** is refused by the index.
