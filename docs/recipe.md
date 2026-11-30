# Recipes

A recipe says what one file-to-file run does: which layouts it reads, what it does to them and
where it writes the result. It is JSON, so the command line (`rectilis apply recipe.json`),
Python (`rectilis.apply(recipe)`) and C (`rectilis_apply(text, ...)`) say the same thing, and a
recorded session that ran one replays it ([replay.md](replay.md)). Nothing is changed in place:
every run reads files and writes a new one.

```json
{
  "rectilis_recipe": 1,
  "inputs": [
    { "path": "chip.gds", "top": "chip", "cell_prefix": "",
      "layers": { "map": { "68/20": "168/20", "81/4": [] }, "unlisted": "keep" } },
    { "path": "cells/inv.gds" }
  ],
  "ops": [
    { "op": "flatten", "cells": ["chip"], "depth": 2 },
    { "op": "rename_cells", "prefix": "A_" },
    { "op": "map_layers", "map": { "66/20": ["66/20", "1066/20"] } },
    { "op": "transform", "rotate": 90, "mirror_x": false, "scale": 2, "offset": [0, 0] },
    { "op": "prune", "cells": ["fill"] },
    { "op": "clip", "boxes": [[0, 0, 1000000, 1000000]] }
  ],
  "output": { "path": "out.oas", "format": "oasis", "dbu": 0.001, "overwrite": false }
}
```

Only `inputs`, each input's `path` and `output.path` are needed. A field the document does not
define is refused, so a misspelt one is never ignored. `rectilis_recipe` is the version, 1 when
left out; another version is refused.

## Paths

A recipe read from a file takes its relative paths from the file's folder. A recipe given as text
to Python or C takes them from the working folder. The output may not be an input or an input's
index, and a layout already at the output's path is replaced only when `overwrite` is true (or
the command line passes `--overwrite`). The output is written beside its path and renamed into
place when it is whole, as every layout output is ([cli.md](cli.md)).

## Inputs

- `path`: a GDSII or OASIS layout, gzipped or not. Its index is opened, or built when there is
  none or it is stale.
- `top`: the one cell to read, with everything under it. Left out, every top cell of the layout.
- `layers`: a layer map the input is read through (below). Left out, every layer as it is.
- `cell_prefix`: put in front of the name of every cell the input defines, before names are
  settled. A cell the input places without defining it keeps its name: it is a reference to a
  cell outside the input.

The inputs are merged into one layout, in order, each input's cells after the cells they place.
When a name is defined by an earlier input already, the two cells are compared as the run reads
them, each through its input's layer map and at its scale: every shape, text and placement with
its properties, the cell's own properties, and each placement by the name the cell it places is
written under, a cell placed without being defined included. A fingerprint of that tells most
pairs apart, and two that agree on it are compared item by item, so no cell is merged on a hash
alone. The same content is one cell, and the later copy is not written, every placement of it
placing the earlier one. Different content keeps both,
the later one renamed `NAME_N` where `N` is its input's place counted from 1 (`_N` again while that
is taken). The report lists the first kind under `merged` and the second under `renamed`. A cell an
input places without defining it takes the definition another input gives. A cell of one input
that another input places is not a top cell of the output.

Inputs in different database units meet at the output's unit: `output.dbu` in micrometres, or the
finest of the inputs' when left out. Each input's unit must be a whole number of it, and the
input's coordinates are multiplied by that number, its `scale` in the report. Any other unit is
refused.

## Layer maps

```json
{ "map": { "68/20": "168/20", "81/4": [], "66/20": ["66/20", "1066/20"] }, "unlisted": "keep" }
```

Each listed layer, `LAYER/DATATYPE`, goes to one layer (renumbered), none (dropped) or several
(copied; a layer kept as well lists itself). `unlisted` is `keep`, the default, or `drop` for the
layers the map does not name. A text goes where a shape of the same numbers goes, its texttype
read as a datatype. The same map is what `rectilis diff --first-map` reads its first layout through,
so a layout written through a map compares empty with its original read through the map.

## Operations

Each operation works on what the ones before it left, and names cells as they are at that point:
after the inputs' prefixes, the names settled between inputs and every rename before it.
Coordinates are in database units of the output. The output holds the cells its top cells place,
so a cell flattened into every parent, or placed only by a pruned one, is not written.

| op | fields | what it does |
|---|---|---|
| `flatten` | `cells`, `depth` | Puts what the cells place into the cells themselves, `depth` levels down (all when left out). `cells` left out is the top cells. An element keeps its properties; a placement flattened away loses its own, counted as dropped. Under a placement turned by other than a right angle, or magnified by other than a whole number, a vertex is rounded to the grid. |
| `rename_cells` | one of `map`, `prefix`, `suffix` | Renames cells, their placements following. A `map` names the cells it changes and leaves the rest; a name it lists that no cell has is `unknown_cell`. A prefix or a suffix renames every defined cell and leaves a cell placed but never defined as it is, a reference to a cell outside the layout, which only a `map` that names it renames. |
| `map_layers` | `map`, `unlisted` | Sends every shape and text through a layer map. |
| `transform` | `rotate`, `mirror_x`, `scale`, `offset` | Mirrors about the x axis, scales by a whole number, rotates by 0, 90, 180 or 270 degrees counter-clockwise and moves by `offset`, in that order, as a placement does. Every cell stays one cell: its content is turned and each placement is turned so it lands where it did relative to the rest. The offset is added in the top cells. |
| `prune` | `cells` | Leaves the cells out, with every placement of them. Leaving out every top cell is refused, as the output would hold nothing. |
| `clip` | `boxes` | Keeps what lies inside any of the boxes, `[x1, y1, x2, y2]`, which may touch but not overlap. A top cell's own shapes are cut at the boxes; a copy of a placement that lies inside one box is kept whole, and one that crosses an edge is flattened and cut. A text is kept when its point is inside, and one on an edge two boxes share is written once. Cut and flattened elements keep their properties. |

`clip` here keeps what `rectilis clip` keeps, and in the same form: the copies of an array inside
a box stay one array, and only the copies that meet a box are visited, so a box over one corner of
a million-copy array costs one copy. For one box over the input as it was read the two write the
same file, byte for byte, which a test holds them to. Under a placement that is not exact, a
flattened repetition is made one copy at a time as it is written, and a repetition of a placement
kept is one offset per copy, each rounded, up to 1,048,576 copies; past that the run is refused
(`too_many_instances`) unless its steps land on whole units, when it stays one array.

## What is carried

Every shape, text and placement with its repetition; element and cell properties; and the first
input's file properties but for the standard ones (`S_`), which describe that input as a whole.
GDSII has no place for a cell's properties, the file's, or any element property that is not a
numbered attribute: those are counted in `dropped.properties`. As in every layout written from an
index, text orientation and presentation, GDSII NODE elements and the form of a path, held as its
outline, are not carried.

## The report

`out`, `format` and `dbu` (micrometres, the decimal the unit was given or read as: 0.001 for
1 nm); `inputs`, each with `path`, `cells` read and `scale`;
`cells`, `shapes`, `texts` and `instances` written, a repetition counted once; `merged` and
`renamed`, each entry `{input, name, to}`; `dropped.properties`, and `dropped.degenerate_cuts`,
the cuts of a clip that met a box and left no area inside it; `bytes_out`. The command line adds
`elapsed_ms` and `peak_rss_bytes`.

A recipe that cannot be run is refused with `invalid_argument` before anything is read: another
version, no input, a layer that is not one, a rename that is not exactly one of its forms, a
rotation that is not a right angle, a scale under 1, overlapping clip boxes, a format the
output's extension does not agree with, or an output that is an input or a layout already there
when `overwrite` is false; every surface asks this before it opens or builds an index, so a
refused run writes nothing at all. A cell an operation names that is not there is
`unknown_cell`. Two cells that would be written under one name are refused too.
