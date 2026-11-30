# View documents

A view is a place in a layout written down, so that someone else - a colleague, a script, an agent -
sees the same place. It is a small JSON document: the file by its content and its path, a cell, a
box that must be visible, a depth, the layers that differ from their defaults, and the rulers. A view
may also name a second layout it compares the file against, whose difference is drawn over the
place. It never holds geometry, so a view of a 10 GB layout is a few hundred bytes, and sending one sends a
place to look rather than the layout.

```json
{
  "rectilis_view": 1,
  "file": {
    "path": "chip.oas",
    "length": 10738215797,
    "content_hash": "xxh3-128-chunked:5f0c2d7e9a14b3c86d21e0f4a7b9c3d1"
  },
  "cell": "TOP",
  "box": [1000, 2000, 5000, 6000],
  "depth": 3,
  "layers": [{ "layer": 1, "datatype": 0, "visible": false }],
  "rulers": [[1200, 2500, 4200, 2500]],
  "against": {
    "path": "chip-rev2.oas",
    "length": 10738301441,
    "content_hash": "xxh3-128-chunked:0b7e44c19fd2a8653c1e90d7a2f4b865"
  }
}
```

The schema is [schema/view-v2.json](schema/view-v2.json). Version 2 adds four fields,
`layer_properties` and the three [below](#version-2-looking-into-a-cell-hiding-cells-a-grid); a
view is written as the oldest version that holds its fields, so a view using none of them is
version 1 ([schema/view-v1.json](schema/view-v1.json)), the same bytes as before, and every build
reads both. A version 1 document naming a layer file is refused, as no build that wrote version 1
knew the field. The content hash is not xxh3-128 of
the file, which is why its prefix says `chunked`: it is xxh3-128 of each 64 MiB chunk of the bytes
as stored (a gzip file's compressed bytes), then xxh3-128 over the length as a little-endian
64-bit integer followed by those chunk digests, each digest and the result taken as the
little-endian bytes of the 128-bit value. The chunks are hashed in parallel, which is why it is
built this way, and the result does not depend on the number of threads. Only `rectilis_view`, `file` and `box`
are required; a field left out keeps the default (the file's top, every level, the layer's own
look, no rulers, no second file). `against` has the shape of `file` and the same rules: a relative
path is read against the document's folder, and the hash is the one the second file's index holds.
A document written before `against` existed reads exactly as it did. `against` may also hold
`show`, how the two are shown: `both` at once, the default, the layout dimmed with what only the
file covers in orange and what only the second covers in blue, or `one` at a time, in the
layout's own colours with the difference outlined in red. Only `"show": "one"` is written, so a
document showing both is the same bytes it was before the field existed and a build from before it
reads it; one showing one at a time is refused by such a build as a field it does not know.

A ruler is one of four kinds, in the file's database units. A distance is written as it always
was, `[x1, y1, x2, y2]`, so a document holding only distances is the same bytes as before the
other kinds existed and reads in a build from then. The others are objects tagged by `kind`: a
chain of segments end to end, `{"kind": "chain", "points": [[x, y], ...]}` with two points or
more; an angle at a vertex between two rays, `{"kind": "angle", "a": [x, y], "vertex": [x, y],
"b": [x, y]}`; and a box, `{"kind": "box", "box": [x1, y1, x2, y2]}`. A kind this build does not
know, or a field a kind does not have, is refused, as any field is; an older build refuses the
three objects the same way.

### Version 2: looking into a cell, hiding cells, a grid

Version 2 ([schema/view-v2.json](schema/view-v2.json)) adds these three fields beside
`layer_properties`. A view that uses none of the four is written as version 1, the same bytes as
before they existed; one that uses any of them is written as version 2, which a build from before
refuses by its version. Both versions are read, and a version 1 document holding one of the four is
refused with the field named.

```json
{
  "rectilis_view": 2,
  "file": { "path": "chip.gds", "length": 53389042, "content_hash": "xxh3-128-chunked:..." },
  "cell": "TOP",
  "context": [
    { "cell": "core", "at": [120000, 80000] },
    { "cell": "sky130_fd_sc_hd__inv_2", "at": [5520, 2720], "mirror_x": true, "angle": 180.0 }
  ],
  "box": [125000, 82000, 127000, 84000],
  "hidden_cells": ["sky130_fd_sc_hd__decap_4", "sky130_ef_sc_hd__fill_8"],
  "grid": { "step": 460, "origin": [0, 0] }
}
```

- `context` is the chain of placements from the top down to the cell looked into. Each step names
  the cell placed, where its origin lands in the cell above (the top for the first step), and how
  it sits: `mirror_x`, `angle` and `magnification`, each written only when it is not the plain
  placement's. A placement that repeats names its copy: `copy: [column, row]` of a grid, or
  `offset: [x, y]` of a list of offsets. The cell looked into is drawn in full colour and the rest
  of the top around it dimmed, taken 70 % of the way towards the background
  (`rectilis_index::style::CONTEXT_DIM`); the box and the rulers stay in the top's coordinates. A
  step that the cell above does not make, as in a view of another revision, is refused by `render`
  with the step named.
- `hidden_cells` are cells not drawn, by name, sorted, each once: neither a placement of one nor
  anything below it. The level of detail stays on: a summary of a cell that places a hidden one
  counts what is left and nothing of the hidden cell, and a cell left with nothing to draw is not
  boxed. A box has the extent of what is left of its cell, its own shapes and texts and the cells
  below it that are still drawn, so a cell that is mostly a hidden one is boxed as small as what
  it still draws, and the viewer fits the view to that extent too, when a top is shown and on Fit.
  A top that the hidden cells leave with nothing to draw has no such extent; the viewer then fits
  its stored box, so that the view stays on the layout and showing a cell again brings it back
  where it was. A name the file does not hold is refused.
- `grid` is lines `step` database units apart through `origin` (default `[0, 0]`), drawn over the
  layout in grey and what the viewer snaps a ruler to. Lines closer than 8 pixels are not drawn
  (`rectilis_index::style::grid_lines`).

A history of views is a list of these documents and needs nothing more: `ViewHistory` in
`rectilis_index::view` keeps the documents a client left, and back then forward gives back the one
it started on, byte for byte.

## What reads and writes one

| | writes | reads |
|---|---|---|
| `rectilis view` | yes: from arguments or a place `--at` finds, `--out` or printed; `--against` adds the second file, `--show one` shows it one at a time | |
| `rectilis render --view` | | the box, cell, hidden layers, hidden cells, context and grid, and the difference from `against` drawn over them as `show` says; refuses a depth, lists colours and rulers as not drawn |
| `rectilis-view` | File > Save view, File > Copy view, with `against` and how the two are shown while a second layout is open | `--view`: everything, keeping the last 16 rulers and showing every level for a depth past 64, as its own keys do; `against` opens the second layout and draws the difference as `show` says |
| Rust: `rectilis_index::view::View` | `to_json`, `write` | `from_json`, `read` |
| Python: `rectilis.View`, made by `Index.view` | `to_json`, `write` | `View.from_json`, `View.read` |
| C: `rectilis_view`, made by `rectilis_view_of`; C++ `rectilis::View` | `rectilis_view_to_json`, `rectilis_view_write` | `rectilis_view_from_json`, `rectilis_view_read` |

Every one of them is the same Rust code underneath, so the same place is the same bytes whichever
surface wrote it: the Python and C smoke tests each write a view and compare it with the one
`rectilis view` writes, and `render --view` draws the one Python wrote.

A script that found a place some other way - a finding's box, a placement, a label - gets its view
from `Index.view(box, frame=True)` in Python or `rectilis_view_of(..., frame = true, ...)` in C. A
place with area is framed among its neighbours, three times its size each way, as the viewer frames
a finding and `--at` a placement; a point or a line is shown in a square ten micrometres on a side,
as a label is; and either way no wider or higher than the top's box, unless the place itself is,
when it is shown as it was given rather than cut to the top. One function frames them all
(`rectilis_index::locate::place_window`), so the viewer, the command line and a script show one
place alike. Go-to is `Index.locate` and `rectilis_locate`: every place a typed name names, each
with the window it is shown in, and whether the search stopped at its limit.

## Why it is shaped this way

- **A box, not a centre and a zoom.** A centre and a scale are a different picture in every
  window size; a box is what must be visible. The viewer fits it into the window it has, with a
  margin; `render` draws it edge to edge at the box's own aspect, which is why `--view` takes
  `--width` and not `--height`. The viewer reads the box's edges as inclusive and `render` as
  exclusive, so the two differ by one unit at the far edges, which shows only on a box a few
  units across.
- **Only what differs, over a named layer file.** `layer_properties` names the layer properties
  file the view's layers are drawn from (fill and frame colours, stipples, widths, names,
  visibility), by its path and its bytes as `file` names the layout, and `layers` lists only what
  differs from it. `render` refuses a layer file of other bytes, as it refuses a layout; the viewer
  says why in the layer bar and shows the view over the defaults. A view with no layer file is
  drawn over the look the reader has: the viewer keeps the layer file it has loaded, since a file
  the reader loaded is the reader's choice, and `render` draws the defaults, or the file
  `render --lyp` names, so `render --view v.json --lyp kit.lyp` is the picture the viewer shows with
  `kit.lyp` loaded. `--lyp` given to either wins over a file the view names, for `--view` and
  `--views` alike, since it is asked for by name. `rectilis view --lyp` names a layer file in the
  document it writes.
- **The file by its content.** The path says where to find the layout; the length and the hash say
  which bytes the view was of. The hash is the one the index already holds, so no client hashes a
  10 GB file to open a view. `render` refuses a file whose bytes differ, because a picture of the
  wrong revision is a confident wrong answer; the viewer shows it and says so in a banner, because
  a person opening a colleague's view on the next revision usually wants to see that place on it.
- **Strict.** A field this version does not know is refused rather than ignored, so a misspelt
  `depht` is an error and not a view that silently opens every level. A newer version is refused
  with the version named.
- **The same view is the same bytes.** Fields are written in one order, layers sorted, so a view
  can be diffed, hashed, committed beside a layout and compared in a test.
- **A place found is still a box.** `rectilis view --at` and the viewer's Go to field find a
  point, a cell's placements or a text label by name and write the box it is shown in, not the
  name: the document says what to look at, and a name found again on another revision may be
  somewhere else.
- **A second file, not a difference.** `against` names the revision to compare with, as `file`
  names the first, and never the difference itself: every reader computes it over the box it
  shows, with the engine `rectilis diff` uses, so the document stays a few hundred bytes for a
  difference of any size. A second file of other bytes is refused by `render` and said in a banner
  by the viewer, as the first is.
- **A relative path.** `rectilis view --out` and Save view write the path relative to the document
  when the layout sits beside it, so a folder of layouts and views can be moved or shared whole. A
  document named through a link is read and written where the link leads, and its relative paths
  are of that folder. The Python and C libraries name a layout by the full path it had when its
  index was opened, so a view made after the process changes folder names the same file.

## Lists of views: bookmarks and sessions

A reviewer keeps a list of places, and hands a colleague a whole review; an agent walking a layout
for an engineer does the same. Both are one document, a **list of views**: the views in the order
they are walked, each with a name and an optional line of note.

```json
{
  "rectilis_views": 1,
  "views": [
    {
      "name": "VDD strap",
      "note": "narrower than the rest of the ring",
      "view": { "rectilis_view": 1, "file": { "path": "chip.oas", "length": 10738215797, "content_hash": "xxh3-128-chunked:5f0c2d7e9a14b3c86d21e0f4a7b9c3d1" }, "box": [1000, 2000, 5000, 6000] }
    }
  ]
}
```

The schema is [schema/views-v1.json](schema/views-v1.json). Each `view` is a view document whole,
read and refused exactly as one is, so a view taken out of a list opens on its own and a list can
name several layouts, each entry saying by its hash whether its file has changed since. A relative
path in any entry is read against the list's folder, and the writers write one when the layout is
in that folder or below it, so a folder of layouts and its list moves whole. A name is one line and
not blank, and neither a name nor a note holds a NUL, which ends a string in C; names need not
differ. A view document given where a list is wanted, or a list where a
view is, is refused as the other (`invalid_input`), never read as an empty or a one-entry list.
Written over, or added to, either is refused (`invalid_argument`) and left as it was: a document is
written only over an empty file or one of its own kind.

**A session is a list.** A bookmark list and a review handed over are the same document, and what
would make a session more - the layouts open, the entry the reader has reached - is not written:
each entry names its own layouts, and where a reader stands in the list is the reader's, as the
size of its window is. The same list is therefore the same bytes however far it has been walked,
which is what lets it be committed beside a layout and diffed.

| | writes | reads |
|---|---|---|
| `rectilis view --add LIST` | adds the view it writes to the end of the list, making it when there is none | the list it adds to |
| `rectilis render --views LIST` | | every view, one PNG each, as `--view` draws one |
| `rectilis-view` | File > Save bookmarks | `--views`, File > Open bookmarks: the Bookmarks panel |
| Rust: `rectilis_index::view::ViewList` | `to_json`, `write`, `append`, `save` | `from_json`, `read` |

Adding to a list (`append`, `rectilis view --add`, Python and C `add`) writes the entries already
there back as they were read, untouched, and only the new entry's paths are made relative to the
list's folder; writing a list somewhere (`write`) is what moves it, and makes every path relative to
the new place. Both follow a link to the list it names. `save`, which the viewer's Save bookmarks
uses, writes under the same lock as `append`, keeps entries added after the list it was given was
read, and writes nothing over a list changed in any other way.

Adding to a list on disk - `rectilis view --add`, `ViewList.add` in Python, `rectilis_view_list_add`
in C - is safe from several writers at once: each waits for the one before on a lock file,
`.<list name>.lock` beside the list. An add leaves it there for good, even one refused for what it
found at the path, since removing it would let two writers lock different files of one name; delete
it only when nothing is adding to the list.

## Not yet

- A link form: one line of text carrying the document, for chat and issue trackers.
- Findings on a view.
- From Python or C, a view's depth, layer looks, rulers, second file, context, hidden cells and
  grid as fields: they are in
  the document a view writes, and `Index.view` makes a view of every level with nothing
  restyled.
- Drawing a view from Python or C, since nothing in the libraries returns an image; `rectilis
  render --view` draws one.
- `render` drawing a depth, the view's colours and its rulers.
- The cell list on the command line: the viewer's cells panel shows it and `cell_rows` returns it
  from Python and C, and no subcommand prints it.
- Queries from Python or C that leave hidden cells out or answer with one side of the placement
  looked into: the libraries' queries have neither, so a script gets the hidden cells and the
  dimmed context back as it gets everything else.
