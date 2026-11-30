# The Python API

`rectilis` is the query engine as a Python extension: the same engine the CLI uses, the same index
files, and the same narrow surface the C ABI exposes, said the way Python says things.

## Installing

Built from this repository with [maturin](https://www.maturin.rs/):

```
cd crates/rectilis-py
maturin build --release
pip install ../../target/wheels/rectilis-*.whl
```

One wheel serves every Python from 3.9 up, because the extension uses the stable ABI.
`scripts/py-smoke.sh` does all of this into a throwaway virtual environment and runs the tests.

## The reference is the docstrings

```python
>>> import rectilis
>>> help(rectilis.Index)
```

That is the reference, and it is not written twice: the docstrings are the Rust doc comments in
`crates/rectilis-py/src/lib.rs`. A test holds every public class, method and property to having one,
so a method added without documentation fails the build rather than appearing undocumented. This
page is the part that is not a list of names.

## The same surface as the C ABI

The claim at the top of this page is checked rather than asserted.
`scripts/check-surface-parity.py`, which `scripts/py-smoke.sh` runs before it builds anything,
lists every method of every `#[pymethods]` block and every function of the module itself, and
looks for a C entry point behind each - and then reads the comparison the other way as well. One with no C call fails the check unless it is named in
the script's own table, with a reason: either the C call is spelled differently, because each
language's callers expect a different name (`Index.cell` is `rectilis_cell_by_name`), or C needs no
such call, because the thing the method does is already how a C caller works (`Index.path` is the
argument the caller passed in).

The table is twenty-one entries against seventy-one methods and functions, and its value is not
the mapping. One added to one surface and not the other has to be written down as a decision instead
of sitting there as a gap - which is how three gaps lasted as long as they did, each reachable
from Python and from nowhere else. The module's own functions were not compared until 2026-11-03,
which was a gap in the check rather than in either surface: all three of them did reach C. The
check finds a missing method, not a method that behaves differently; the tests on either side are
what hold the behaviour.

Since 2026-11-03 it reads the comparison **both ways**, over the ninety C entry points as well.
Until then a C call with nothing behind it in Python passed in silence, and that is the direction
the work comes from: a region's connected pieces, a file's top cells and the run-to-run comparison
all reached the C ABI first. The other way needs no second table, because an entry of the first
one names the C call it goes to - so the same table read backwards says which entry points are
accounted for. What is left is five **families**, each a shape of call a Python caller never has
(`_free`, `rectilis_index_close`, `rectilis_error_*`, a `_count` Python gives as a list's length, an
`_at` Python gives as the list itself), and twelve single calls whose answer comes some other way:
`rectilis_diff_oct` is `diff(octilinear=True)`, the five `rectilis_finding_*` readers are the keys of
a row of `check`, the four `rectilis_place_*` ones the keys of a row of `compare`, and
`rectilis_version` is `rectilis.__version__`, which is not a call at all.

The two accessor families are deliberately narrow. `_at` and `_count` are the shape of stepping
through a handle, and left as bare suffixes they would excuse any future call ending that way - a
capability named `rectilis_density_at` would be waved through with no Python behind it. So an `_at`
is a family only when the same thing is also counted, and a `_count` only when that thing has
another call of its own.

## Using it

```python
import rectilis

layout = rectilis.Index("chip.oas")          # builds the index if there is none; once
top = layout.top_cell()
print(layout.format, layout.cell_count, layout.bbox(top))

# Every polygon of a window, flattened through the hierarchy.
for layer, datatype, points in layout.polygons(top, region=(0, 0, 100_000, 100_000)):
    ...

# What two revisions do not share. `layers` leaves the rest unread.
after = rectilis.Index("chip-after.oas")
answer = layout.diff(top, after, after.top_cell(), sliver=1, layers=[(1, 0), (2, 0)])
if answer["area"]:
    for entry in answer["layers"]:
        print(entry["layer"], entry["area"], entry["bbox"])
```

`refused` and `rounded` hold the rows `rectilis diff --json` writes, built once in the engine:
`{"side", "layer", "datatype", "at"}` and `{"side", "cell", "at"}`, the cell by name and `at` the
box to look in, a tuple here as every box is.

**Migrating from an earlier version.** These rows used to carry the box under `bbox`, and a
`rounded` row named its cell by its integer id. The box is under `at` now, and `cell` is the
cell's name as a string: a script that read `row["bbox"]` reads `row["at"]`, and one that passed
`row["cell"]` on as an id gets it with `cell(row["cell"])` of the index on that row's `side`. The `layers` rows of the
same answer keep `bbox`.

`layers=None`, the default, compares every layer; `layers=[]` asks for none and raises
`ValueError` with `code` `invalid_argument`, as an empty list is refused on every surface, because
a comparison of nothing would report two different files equal.

Coordinates are database units, integers throughout; `meters_per_dbu` is what one step is worth.

### What the file holds, and what it calls it

Everything that takes a layer takes numbers, so a script needs a way to learn which numbers a file
uses before it can loop over them:

```python
for layer, datatype in layout.layers():                  # ascending, each once
    print(layout.layer_name(layer, datatype),            # None when the file names nothing
          layout.merged(top, layer, datatype).area)

for entry in layout.layer_names():                       # the file's own table
    if entry["text"]:
        continue                                         # a textlayer range, not a geometry one
    print(entry["name"], entry["layers"], entry["datatypes"])

for one in layout.labels(top):                           # what the layout calls its nets
    print(one["text"], one["layer"], one["at"])
```

`layer_names()` is empty for GDSII, which carries no layer names, and for an OASIS file with none;
an empty list is the answer rather than a failure. The `text` flag is not decoration: a LAYERNAME
record says whether its ranges are a layer and datatype or a **textlayer and texttype**, so a
caller that ignored it would map a label's name onto geometry and read a layer no shape is on.

`labels` takes the same `region` as `polygons`. A label is how a layout says what a net or a pin is
called, so without it a script can read a shape and not say what it is.

```python
props = layout.properties(top)                            # {"cell": [...], "elements": [...]}
for element, found in props["elements"]:                  # element: its place in the cell
    for p in found:
        print(element, p["name"], p["values"])
print(layout.file_properties(), layout.property_count())
```

Every property the file carries is kept: the file's own, each cell's and each element's. A GDSII
property is named `S_GDS_PROPERTY`, as OASIS names one, with the attribute number and the value's
bytes as its values, so a script reads either format's the same way. A value is a `float`, an
`int`, a `str` or, for bytes that need not be text, `bytes`. They are read only by these calls, so
a query never pays for them.

## How much a file holds, without reading it

```python
stored = sum(c["records"] for cell in layout.cells()
             for c in layout.layer_counts(cell))
whole = sum(t["expanded"] for t in layout.layer_totals(layout.top_cell()))
```

Two numbers, and they answer different questions - the **record count** and the **hierarchy
total**, as `GLOSSARY.md` names them. `layer_counts` is one cell's own definition -
`records` is how many records it holds and `expanded` how many that is once every repetition
**inside** it is counted - so adding it up over `cells` gives the file's size in records.
`layer_totals` is what the hierarchy at a cell holds, counting a placed cell once per placement,
which is how many shapes a chip has. A cell placed eight times contributes its shapes eight times
there and once here, and a top cell that only places others stores nothing at all while its
hierarchy holds everything: in the fixture the tests use, the first number is 2 and the second 16.
Either is the wrong answer to the other's question, which is why they are named apart rather than
offered as one `count`.

`cell_rows(top, order="name")` is the cell list under a top, as the viewer's cells panel shows
it: one dict for each cell the top's hierarchy reaches, with `id`, `name`, `area` (its box's),
`placements` (how many times it is placed under `top`, repetitions counted) and `shapes` (its own,
repetitions expanded, texts not counted), sorted by `"name"`, `"area"`, `"placements"` or
`"shapes"`, the largest first for the last three. The most-placed cell is
`layout.cell_rows(top, "placements")[0]`, and its share of the chip is its `layer_totals` times its
`placements`.

Neither reads geometry. Both come from counts the index already holds, so they cost nothing like
the query they replace - before this, counting a layer's shapes meant flattening the whole cell
with `polygons`, reading every shape in the file for a number the index was carrying all along.
And that route could only ever give the hierarchy total: `polygons` flattens, so there was no way
at all to learn what a cell stores.

`cells` is what makes them askable for a cell you cannot name: it walks every cell, where
`top_cells` gives only the ones nothing places. The ids are the index's own, and nothing promises
they run from zero, so there is no range to build instead.

## What the index knows about a cell

`layer_counts` is per layer; `cell_info` is the cell itself.

```python
row = layout.cell_info(top)
row["shape_records"], row["text_records"]     # what its own definition holds
row["instance_count"]                         # placements, a repetition counted per copy
row["depth_below"]                            # how far the hierarchy goes under it
row["ghost"]                                  # placed somewhere, defined nowhere
```

The first two are the record count of the cell across every layer at once. The last three had no
route here at all before this call: a script that wanted a cell's placement count, the depth under
it, or whether it was a cell something places and nothing defines had to run `rectilis stats --json`
and parse the report. Nothing of the cell is read to answer any of it.

The file-wide figures that command prints are these summed over `cells`, which is how the command
arrives at them too, so there is no separate call:

```python
placements = sum(layout.cell_info(c)["instance_count"] for c in layout.cells())
ghosts = sum(1 for c in layout.cells() if layout.cell_info(c)["ghost"])
```

A top cell that only places others has a placement count of everything and a record count of
nothing - in the fixture the tests use, eight placements and no shape of its own. Reading one for
the other calls that chip empty.

Whether the index chose to tile a cell is deliberately not reported. It is a property of how the
cell was stored rather than of what the file holds, and there is nothing for a caller to do with
it: a windowed read already uses the tiles where they exist.

## The geometric operations

A `Region` is an area of the plane: what a merge or a boolean operation comes to. Its area and
perimeter are exact integers however it was arrived at.

```python
metal = layout.merged(top, 1, 0, region=(0, 0, 100_000, 100_000))   # one layer, merged
print(metal.area, metal.perimeter)

thin = metal.narrower_than(140)            # the width rule: where it is too narrow
tight = metal.gaps_narrower_than(140, (0, 0, 100_000, 100_000))     # the spacing rule
for ring in thin.rings():                  # the outline, to draw or to write out
    ...

print(len(thin.components()), "places are too narrow")   # pieces, not rectangles

rectilis.boolean(a, b, "xor")                # from your own polygons
rectilis.merge([[(0, 0), (10, 0), (10, 10), (0, 10)]])
```

`merged` is where these are meant to be used: on a layer of an indexed file, bounded by a region.
Everything is exact and rectilinear - a polygon with a diagonal edge raises `ValueError` here,
because this engine takes rectilinear geometry only. `boolean_oct` below is the one that takes it.

`components` is what turns a rule's answer into a count of places rather than a count of
rectangles. A region is held as rectangles that tile an area, which says nothing about how many
separate pieces there are, so `len(thin.rects())` would report one too-narrow channel as two or
three. Each piece is a `Region` of its own and the pieces' areas add up to `area`. Connected as
closed sets: two parts meeting at a single corner are one piece, though `rings` gives each part a
ring of its own.

`turned` takes multiples of 90 degrees and `scaled` whole numbers; anything else raises, because it
would take the region off the axes or off the grid, and the nearest region to a diamond is not the
diamond.

## Geometry at forty-five degrees

`boolean_oct` is the other engine: it takes octilinear operands - every edge horizontal, vertical
or at forty-five degrees - and answers with an `OctRegion`. Anything at another angle still raises,
since that is curvilinear data and a separate problem.

```python
diamond = [(10, 0), (0, 10), (-10, 0), (0, -10)]
r = rectilis.boolean_oct([diamond], [], "or")

r.area_eighths            # 1600: two hundred square units, counted in eighths of one
r.perimeter               # (0, 80): orthogonal halves, then diagonal halves
r.perimeter_approximately # 80 * sqrt(2), the one approximation, and yours to ask for
r.bbox_halves             # the box it fits in, in half database units
r.rings()                 # the outline, in half database units
r.trapezoids()            # what it is held as, in half database units

r.clipped((0, -10, 10, 10))        # cut to a box, whose coordinates are WHOLE units
r.opened(1)                        # the sliver rule: see below
```

Three units, none of them an oversight. Two diagonal edges with integer endpoints meet at a *half*
database unit, so the coordinates are doubled and every vertex stays exact. The area is then a
whole number of **eighths** of a square unit - a triangle one unit on a side covers half of one -
so an engine reporting whole units could only round. And an octilinear perimeter is
`a + b * sqrt(2)`: since 1 and `sqrt(2)` are independent over the rationals the pair is unique, so
nothing is lost by keeping it a pair and only an approximation could make it one number.

`diff(..., octilinear=True)` compares with that engine, so a layer it would otherwise refuse is
answered. The totals then arrive under `area_eighths` rather than `area`, and `octilinear` in the
result says which engine ran:

```python
answer = layout.diff(top, after, after.top_cell(), octilinear=True)
answer["area_eighths"]          # exact, in eighths of a square database unit
answer["area"]                  # KeyError: this run did not measure in square units
answer["layers"][0]["bbox"]     # whole database units, unlike everything else octilinear
```

The key is renamed and not reused on purpose. A caller reaching for `area` gets a `KeyError`
instead of a number eight times the size it meant - and if you divide `area_eighths` by eight to
get square units, note that `//` floors, which is the rounding this whole engine exists to avoid.
Use `divmod` and look at the remainder, or keep the eighths.

It does **not** help with `rounded`. A placement turned by other than a right angle has its
geometry rounded onto the grid by the query, before either engine sees a polygon, so choosing this
one changes nothing about that and `complete` stays false.

`sliver` works with it. The rule keeps its meaning - what is more than `2 * sliver` across in both
axes survives - which is not the same as coming back unchanged: a rectangle does, because shrinking
and growing a box are inverse, and a diamond does not, because its tips are genuinely thinner than
the rule.

## The rules, on geometry at forty-five degrees

`components` is here too, and on this engine a piece and a ring part company: two diamonds
meeting at their tips are **one** piece with **two** rings, because a piece is a connected set and
a ring is a boundary. Without it an octilinear check could find a violation and have no way to say
how many there were.

An `OctRegion` carries the same rules a `Region` does, and the width rule is the one worth seeing
on a diamond, because it is the question a forty-five degree layout asks and the one a rectilinear
engine cannot answer about this shape at all.

```python
d = rectilis.boolean_oct([[(10, 0), (0, 10), (-10, 0), (0, -10)]], [], "or")

d.at_least_wide(10)        # not empty: a box of side 9 fits with room to move
d.at_least_wide(11)        # empty: a box of side 10 fits in one position, which has no area
d.narrower_than(10)        # the four tips - four rings
d.gaps_narrower_than(4, (-20, -20, 20, 20))     # the spacing rule, told where the world ends
d.not_enclosed_by(other, 2)                     # the enclosure rule
d.grown(2), d.shrunk(2), d.opened(2)            # sizing
d.translated(1000, -7)                          # exact, and no re-sweep
d.turned(90), d.mirrored(), d.scaled(3)         # exact, by re-sweeping
d.rounded("outward"), d.rounded("inward")       # onto the whole-unit grid, for a file
```

The largest axis-aligned square inside `|x| + |y| <= 10` has side 10 - its corners sit at
`(±5, ±5)`, where `|x| + |y|` is exactly 10 - so the rule holds somewhere up to `width = 10` and
nowhere at 11. What a box fits in plus what it does not is the whole region, which is the property
to lean on if you are checking your own arithmetic against it.

A box and not a radius, as for `Region`: a radius takes the same amount off each side, so it can
only ever express an even width and cannot say "narrower than seven". `gaps_narrower_than` needs a
box saying where the world ends, because outside any shape the gap is infinite and no spacing rule
can be broken there; it is in whole database units, as every box a caller hands this engine is, and
`(-2**62, -2**62, 2**62, 2**62)` is a perfectly good way to say "no edge".

It is also the one of these that can raise. Its box *is* the universe rather than a selection, so a
box past what the engine can hold doubled is clamped - and that can change the answer, but only
within `space - 1` of a side the clamp moved, because a point's answer depends only on the set that
near it. So the whole world is answered and only a region sitting right against the bound is
refused.

`translated` is the transform that needs no re-sweep, since a move changes no trapezoid's shape.
`turned`, `mirrored` and `scaled` are exact as well, and they are **not** a relabelling of corners:
a decomposition into trapezoids with *vertical* sides is not one when the sides are horizontal, so
the outlines go back through the engine and come out decomposed again. Each of the three carries a
forty-five degree edge onto a forty-five degree edge and a half unit onto a half unit, which is
what makes them exact; an eighth of a turn does not, and raises rather than approximating. So does
a scaling that would carry the region past what the engine can hold doubled, for the reason
`translated` gives.

These arrived after the rest of the surface, and the earlier version of this page said there was
deliberately no transform at all. The difficulty was real but it was an implementation one, not an
exactness one.

`rounded` is the one operation here that is **not** exact, and it exists because a file cannot be.
A file's coordinates are integers in its own database unit, and a vertex of this region can sit on
a half unit, so a file either moves such a vertex or does not hold the region. `rounded("outward")`
gives parts whose union **contains** the region and `rounded("inward")` parts whose union is
**contained by** it, so writing both puts the exact region between two files. Where the region is
already on whole units the two are the same list, which is the common case: a half unit needs two
diagonals of *opposite* slope to cross, so a difference made by moving a parallel edge, or by an
even displacement, has none. `rectilis diff --out` and `--out-inner` are this pair at the command
line.

Parts and not a merged outline, and the outward parts **overlap** where they grew into each other,
so take their union rather than their sum - which is what a layout reader does with geometry anyway.
Every slope survives, because what moves is each edge's supporting line and not its two ends, so
what you write is still octilinear and `boolean_oct` reads it back.

## The checks

The rule operations above answer about a region you already have. `check` answers about a whole
cell: it walks the area, reads each layer with the halo its rule needs, and gives one finding per
violation however large or oddly shaped it is.

```python
report = layout.check(
    top,
    space=[(1, 0, 50)],                 # layer, datatype, units
    width=[(1, 0, 60)],
    enclosure=[(1, 0, 2, 0, 30)],       # inner layer/datatype, outer layer/datatype, units
    area=[(1, 0, 1000)],                # layer, datatype, square units
    enclosed_area=[(1, 0, 4000)],       # the same, about the holes
    perimeter=[(1, 0, 200)],            # layer, datatype, units of boundary
    over=None,                          # the cell's own box by default
    region_side=0,                      # 0 chooses one per rule, from the area and its reach
    limit=0,                            # 0 is no limit
)

if not report["clean"]:
    for f in report["findings"]:
        print(f["rule"], f["bbox"], f["area"], f["perimeter"])
        rectilis.merge(f["rings"])        # the violation's own outline, back as a Region
```

Rules are tuples of numbers, not strings: parsing `"1/0:50"` here would be a second copy of the
command line's parser and eventually a different one. Nothing is expanded, either - a tuple names
the layer and datatype exactly, where `rectilis check --space 1/0:50`'s bare-layer form expands over
the datatypes an index holds.

`rules` carries one row per rule - its kind, its layers, its distance, its `reach`, the
`region_side` it was walked with, and how much it found, over how many regions, with how many violations fused across a
region cut. `box` is the area that was walked, because a clean verdict is only of the area walked.
`region_side` bounds the memory the walk takes and never changes the answer.

The one thing this does that the command line does not: **it holds every finding in memory.**
`rectilis check --findings` writes a line per finding as it goes and reports only the count, so it
can check a die with a million violations; this builds the list. `limit` is the honest bound -
it stops the walk, and `stopped` then says the answer is of what was reached rather than of the
whole area. A caller who wants them streamed wants the command line and its JSON Lines.

A rule that measures less than two units raises, rather than reporting nothing: nothing that is
not touching is closer than that, so such a rule is kept by every layout there is and an empty
answer would read as the rule being kept. An area rule has the same floor for its own reason - the
smallest shape this grid can hold is one unit by one - and a perimeter rule a floor of five, that
shape's boundary being four; each raises with a message that says which. A
rule about a layer the index does not hold is kept and not refused: nothing on an empty layer is
too close to anything.

`area` **reaches** much further than the distance rules, and that is the one thing to know about
calling it. Every rule here has a reach beyond which nothing can change its answer, which is what
lets the walk read each region with a halo of the reach and get the answer one pass would give;
for a clearance, a width and an enclosure that reach is the rule's own distance. An area is a
property of a whole shape, so no bounded neighbourhood can tell you what it is - but the rule asks
only whether the area is *under* a number, and that question is local, because being under the
number bounds the shape: a connected shape spanning `n` units needs at least one unit of area in
each of those `n` columns, so its area is at least `n`. A shape reaching the rule's own area past a
region therefore holds at least that much and keeps the rule.

So `area=[(1, 0, 140000)]` has a reach of 140,000 database units. `over` needs no special case - a
shape that leaves the box and carries on that far keeps the rule - but `region_side` does: a region
of side `s` is read as `(s + 2 × reach)` squared, so one narrower than the reach is nearly all halo.
`region_side=0` therefore chooses at least twice the reach, and each row of `rules` says which side
it used. Measured on a 2.8 by 1.76 mm block with 985,000 shapes on the layer: 6 s at twice the
reach against 151 s at the side a plain 64-by-64 division would have chosen, for the same 537
findings.

An area rule is measured on the **merged** layer, so two abutting rectangles are one shape and the
rule is about what they make together, and a hole does not count towards the area.

How large a hole may be is `enclosed_area`, which is that different question. A **hole** is a void
the merged layer encloses - a bounded connected component of its complement - and that definition
settles the awkward cases without a special case for any: an island inside a hole is layer and not
void, a notch open to the outside is not a hole, and the room around a shape is not one either. Its
reach is its own area as well, by the same lemma applied to the complement. The two are separate
rules because they are separate questions, and a real deck gives them different numbers.

`perimeter` asks a third question about the same shapes, and it is on purpose not a foundry rule:
the public library-exchange format has keywords for a minimum area and a minimum enclosed area and
none for a minimum perimeter, because a boundary is something a rule deck measures on a layer
rather than something a place-and-route tool honours. `perimeter=[(1, 0, 200)]` reports the shapes
whose boundary is shorter than 200 database units, holes counted, and every finding carries its
`perimeter` beside its `area` whatever rule reported it.

It is not `area` in other units. An area ranks a shape by extent times width, a boundary by
extent, since a 1-wide shape's boundary is about twice its length - so a 1 by 100 sliver holds 100
square units with 202 of boundary, and `area=[(1, 0, 200)]` reports it where `perimeter=[(1, 0,
200)]` clears it. Its reach is **half** its number, the only rule here whose reach is below its
own figure: a connected shape's boundary is at least twice its box's width plus height, so a shape
spanning half the number already has all of it. The maximum direction is not offered, because that
same lemma would have the walk know a shape breaks the rule without holding the shape that proves
it.

## What an edit did: two runs compared

`rectilis.compare` takes two runs of `check` over the same design, earlier first, and answers what
the edit between them fixed, broke and left alone. It is a function of the module rather than a
method of an index, because it reads what the runs reported and never the design.

```python
before = layout.check(top, space=[(1, 0, 200)])["findings"]
after = rectilis.Index("edited.oas").check(top, space=[(1, 0, 200)])["findings"]

for place in rectilis.compare(before, after):
    if place["change"] == "new":
        print(place["rule"], [after[k]["bbox"] for k in place["after"]])
```

Each place carries its `rule`, its `change` - `"new"`, `"fixed"`, `"changed"` or `"unchanged"` -
and `before` and `after`, which are **positions in the two lists given**. So the findings
themselves are read back out of those lists, as above, and nothing of the geometry is copied.

The answer is per **place** in the design and never per row of either run, because this field has
no identity for a violation that survives an edit: a checker numbers its findings per run, and the
numbers move when anything moves. Two findings are the same place when they are of the same rule
and their geometry overlaps, by area rather than by touching - touching would chain every
neighbouring violation into one place. Overlap is not a pairing, so a place is a connected group of
what overlaps what and each side's count is part of the answer: an edit can split one violation
into two or join two into one, and then the runs do not agree on how many a place holds.
`"changed"` - broken in both runs and the geometry differing - is the one a row join cannot
produce at all, and it is why the comparison is geometric.

`tolerance` is how far a violation may have moved and still count as the same place, in database
units, for a design whose cells shifted. It is spent once rather than once on each side, and it
decides what *matches* and never what counts as unchanged: a place matched only because of it is
`"changed"`, the geometry not being the same.

```python
places = rectilis.compare(before, after)
if any(place["change"] == "new" for place in places):
    raise SystemExit("the edit introduced a violation")
```

Only `rule` and `rings` are read from each finding, so a dict `check` returned goes straight back
in with its `area`, `perimeter` and `bbox` left alone. A findings **file**, as
`rectilis check --findings` writes one, names that same geometry `piece`; a row read from one is
given as `{"rule": row["rule"], "rings": row["piece"]}`, and the error says so rather than only
that a key is missing. `rectilis compare` on the command line reads those files directly, which is
the form to reach for over stored artefacts long after the layouts have gone.

## Handing a place to a person

A place a script finds is handed over as a **view document**, the small file the viewer opens and
`rectilis render --view` draws ([view.md](view.md)); a run of them is a **list of views**, which the
viewer opens as its bookmarks and `render --views` draws one picture each. Both are written with
the same code the command line uses, so a view Python writes is the bytes `rectilis view` writes.

```python
found = layout.locate("io_in[10]")          # every place the text names, as Go to reads it
pin = found["places"][0]
view = layout.view(pin["window"])           # a view of the window it is shown in
view.write("pin.view.json")
rectilis.ViewList.add("review.views.json", view, name="io_in[10]")

report = layout.check(top, space=[(1, 0, 200)])
for f in report["findings"][:10]:           # any box a call returns, framed as a finding is
    rectilis.ViewList.add("review.views.json", layout.view(f["bbox"], frame=True))
```

`ViewList.add` may be called by several threads or processes at once, which wait for each other on
a lock file, `.<list name>.lock` beside the list. An add leaves it there for good, even one refused
for what it found at the path: removing it would let two writers lock different files of one name.
Delete it only when nothing is adding to the list.

`locate` reads a point, a box, a cell's name or a text label (`VDD*` matches by prefix), and lists
every place: each placement of a cell before the labels, each with its `kind`, where it is and the
`window` it is shown in, and `truncated` when the search stopped at a hundred of a kind. A name that
is both a cell and a label is both, because a guess between them would be wrong half the time.
`view(box, frame=True)` is how every other place becomes a view without a call of its own: a
finding's `bbox`, a placement's `box`, a label's point. `View.read` and `ViewList.read` read either
document back, and each refuses the other with `invalid_input`, naming what it is.

## The width or the gap at a point

`measure_at` asks what a rule would see at one place: the width of a layer at a point inside it,
or the gap at a point outside, with the two edges that face each other across it. It is the same
search the viewer's `W` runs, the C ABI's `rectilis_measure_at` and `rectilis measure`.

```python
got = layout.measure_at((120, 40), layers=[(68, 20)])
pair = got["pairs"][0]
pair["kind"], pair["distance"]        # ("width", 140) on a wire 140 units wide
pair["first"], pair["second"]         # each edge as two points, lower end first
```

The metric is the rules' own: the side of the widest square that lies in the layer (or in its gaps)
and covers the unit square up and right of the point. So a width `d` is where
`merged(...).narrower_than(d + 1)` holds that unit square and `narrower_than(d)` does not, and a gap
the same with `gaps_narrower_than`; a script can check one against the other. One pair comes back
per layer, widths first. Each edge is cut to the square the answer was read in, which reaches past
the point by more than the distance on every side (at least 1,024 database units, or the reach when
that is less), so an edge that runs on past it is given only as far as that square. A layer that
cannot be measured is listed under `unmeasured`: `off_axis` when a shape near the point has a
slanted edge, `beyond_reach` when the width or gap is past `reach` (2^17 database units unless
given) or nothing bounds it. A `reach` of 0 is refused with `invalid_argument`, as it is from C and
the command line. Without `layers` every layer with a shape within 1,024 database units of the point
is measured; an empty list is refused. The polygons one look reads are held to an eighth of the
index's memory budget (`budget_exceeded` past it).

## Writing a layout: recipes

`rectilis.apply` runs a recipe ([recipe.md](recipe.md)) and is the call that writes a layout from
a script: read one or more layouts, merge them, flatten, rename, map layers, transform, prune or
clip them, and write the result. The recipe is a `dict`, or its JSON text, and the answer is the
report `rectilis apply` prints, without its time and memory. Relative paths are taken from the
working folder.

```python
report = rectilis.apply({
    "inputs": [{"path": "chip.gds"}, {"path": "cells/inv.gds"}],
    "ops": [{"op": "map_layers", "map": {"68/20": "168/20"}}],
    "output": {"path": "chip-168.oas"},
})
report["cells"], report["merged"], report["renamed"]
```

A recipe that cannot be run is `ValueError` (`invalid_argument`) before anything is read; a cell
an operation names that is not there is `unknown_cell`; an output that would replace an input, or
a layout the recipe's `output.overwrite` does not let it replace, is refused before any index is
opened or built, so nothing is written. `rectilis_apply` is the same call in C.

## What bounds the memory

`Index(path, memory_budget=...)` takes the budget the command line's `--memory-budget` takes, and
the same least value: under 64 MiB it raises `memory_budget_too_small` at once, whether or not the
index has to be built, so the same budget gets the same answer from every surface and from a
second open as from the first. The flat queries - `polygons`, `labels` and `merged` - decode
within that budget as `rectilis clip` does within `--memory-budget`: a block within an 8th of it
(at least 32 MiB), one big record within half of it and the instance blocks held at once within a
quarter (at least 64 MiB). At the default budget of 2 GiB that is 256 MiB a block and 512 MiB
held, no less than the engine's own defaults. A walk from the cell that would hold more instance
blocks than that is refused before the query runs, with `held_over_budget` and the limit
`held_bytes`; a block or a record that decodes to more than its share fails during the query with
`budget_exceeded`. Python, C and the command line give the same code for the same layout and
budget.

`polygons` builds a list before it returns it, so **the region is what bounds the memory**, as it
is everywhere else in the engine. Asking for a whole 10 GB die in one call will try to hold it.

`shapes` is the same query as an iterator, and there the memory goes with a square of the region
rather than with the answer:

```python
for layer, datatype, points in layout.shapes(top):     # a whole die, a square at a time
    ...
```

`chunk` is the side of that square in database units, and 0 lets the engine choose it - sixteen
squares over the region, which costs about 1.4 to 1.8 times what one `polygons` call costs. That
number is the point of the default rather than a footnote: the walk first borrowed the square size
`diff` chooses, and **that cost up to 244 times one query**, because a comparison's step does work
in proportion to its region while a shape query's step pays a fixed descent of the hierarchy
whatever it finds there. Sixteen squares is also a trade and not a free lunch, and the trade is
coarser than it sounds: one square's shapes are held at a time, so what is held is whatever the
**densest** square holds, not a sixteenth of the answer. Where the shapes are spread evenly it comes to about a
sixteenth in practice; where they sit in a patch a quarter of the window across, sixteen squares
take one per cent off the peak, and on a nearly empty window they take nothing off it and still
cost 1.8 times one call. The promise is that the iterator
holds a square of the answer rather than the file - a square you can make as small as you like -
not that it holds any fixed fraction of it. Pass `chunk` for a tighter one, sized for the
densest part of the region, and expect to pay for it - 64 squares cost about 2.4 times one query,
256 about 5.4, and 4096 about 53.

For an **absolute** bound, pass `budget` instead: the most **points** one step may hand over. The
region is then cut only where the budget asks, so a region holding less than the budget is walked
once whatever its size, and a crowded one is cut until each step fits. Where the bound has to hold
without knowing the layout, that is the cheaper way round: the same fixed side hands over peaks
sixty-four times apart on two layouts of the same size, so a side chosen for the worst case cost
9.4 times one query on an evenly spread million polygons where `budget=1000` cost 1.9, both holding
the same peak of 992. On a layout crowded enough to need that side anyway the two cost about the
same. `chunk` and `budget` are two answers to one question, so passing both is a `ValueError`.

Points rather than polygons, because points are what you hold: about 16 bytes each, plus 32 or so
per polygon for its vector, so the budget is close to a bound in bytes. A budget in polygons was
honoured exactly - no step ever handed over more polygons than it asked for - while a step held
**470 times** what a caller sizing for rectangles would expect: ten thousand 2,000-point polygons,
a budget of 100, and a step carrying 182,000 points, 2.8 MiB where 6 KiB was asked for. The public
corpus cannot show this, a polygon in it being 4.0 to 4.1 points over 1.2 million of them, but the
format allows thousands and merged boolean output, an OPC'd mask layer and analog geometry all
reach that order. Nothing is lost for a caller who wanted a count instead: a polygon holds at
least three points, so a budget of N hands over at most N/3 polygons, where a budget in polygons
bounds the points not at all.

Two things come with a budget. **A step may hand over nothing without the iteration being over**:
a square that was too full is thrown away and replaced by the two halves of its longer side, which
yields nothing itself. An ordinary `for` loop never notices, because it only asks for the next
polygon. And a budget below what one indivisible thing holds cannot be met - shapes with the same
bounding box are separated by no cut, and neither is a single polygon of more points than the
budget - and there the answer stays whole and the budget gives way, never the other way round.

Halving the longer side is where the measurement landed rather than where it started: cutting a
too-full square into four or sixteen leaves parts far under the budget, each paying its own
descent, so a coarse cut re-creates inside the budget the over-cutting the budget replaces. Over
three layouts and three budgets, halving had the lowest worst-case cost at every budget and kept
the steps that carry the answer within 1.35x the fewest possible, where quarters reached 2.7x and
sixteenths 2.9x. It is a worst-case choice and not a free one: on an evenly spread layout at a
loose budget, quarters are up to 45% cheaper. `shapes` also
carries a `steps` count, which is how many squares have been walked; it is useful for progress,
and it is the only thing a budget changes that a caller can see.

The
polygons are the same ones `polygons` lists, in the order the squares are visited rather than the
order one window gives - and **each exactly once**, which is less obvious than it looks: cutting a
region does not cut the polygons in it, so a polygon lying across a cut meets two squares, and the
iterator decides which of them owns it. Stopping early is normal and costs nothing; the engine is
only asked for the next square when you ask for the next polygon, and `Ctrl-C` is seen between
squares.

`polygons` takes `exact=True` for the same fact in the form a listing call can carry it. A
placement carries a database unit onto a database unit only when its turn is a quarter of a circle,
its magnification a whole number and its displacement whole; where it cannot, the engine rounds and
says so. With `exact=True` the call raises `ValueError` naming the cells that rounded - by name and
index both - instead of handing back geometry that looks exact. The default keeps every existing call as it was. It asks to be *told*, not for a better
answer - there is none to compute, the format having no coordinates between grid points - so a
caller measuring sets it and a caller drawing leaves it alone.

`shapes` raises `ValueError` when a cell under the one you asked about is **placed so the engine
cannot put its geometry on the grid exactly** - the three cases just named. The ownership rule
above cannot be used there, because it rests on the engine keeping a polygon whenever its bounding
box meets the region, while a placement turned off the axes makes it cull more closely than that.
The owner could be a square that never receives the polygon, and the polygon would be missing with
nothing said. `polygons` has no such difficulty, because one query is one answer; the refusal names
it.

The refusal is wider than that reason, deliberately: it fires on anything the engine reports as
rounded, which includes a quarter turn with a magnification that is not whole - a case that loses
nothing, since an axis-aligned magnification keeps the rule's premise true. Narrowing it would need
the engine to say which of the three reasons it rounded for, and it does not.

**The refusal can arrive after some polygons have.** The iterator asks square by square, so a
window whose first squares hold only straight geometry yields those polygons and then raises when
it reaches the placement. That is the region-sensitivity working - a window nowhere near a rounded
cell is answered rather than refused - but it means the exception is part of the iteration and not
a check at the start. Wrap the loop, or call `polygons(..., exact=True)` first if you want the
answer before you start reading.

`diff` never holds a die either.

It walks the area in regions itself and returns only the totals. `region_side` sets how finely,
which bounds the memory and not the answer.

## Errors

Anything the engine refuses is a `ValueError`; a file it could not read is an `OSError`. A caller
that mistyped a path and a caller that asked for something impossible want different `except`
clauses, so they get different exceptions.

Every one of them carries three attributes. `code` is the stable name of the failure, such as
`"unknown_cell"`: compare it, and leave the message for a person. `exit_code` is the number the
command line exits with for the same failure. `limit` is `None`, or a dictionary when the failure
is a limit that was passed: `name` and `limit`, the limit and the value it had; `need` and
`need_at_least` where the engine knows what the work needed; and `suggested`, the memory budget to
pass, where raising it is the remedy. The codes, their exit codes and the limit names are one table
for the command line, Python and C, in [errors.md](errors.md). Only the code `io` is an `OSError`,
and not even that from `diff`, which has only ever raised `ValueError`.

## Threads

One `Index` may be asked things from several threads at once - it holds a mapped file and a
read-only index - and the engine releases the interpreter lock while it works, so the threads do
not queue behind each other. The engine's own parallelism is inside a call.

## Not here yet

Arrow tables, so `polars` and `pandas` take a result without a copy. A layout is written by
`rectilis.apply` alone: a layout cannot yet be built shape by shape from a script.
Drawing a view to a PNG is the command line's (`rectilis render --view`), since nothing in the
libraries returns an image. The rules
take a number of database units and no unit suffix, unlike the command line, which refuses a bare
number: here the value is an integer and there is no second way to read it. See
`docs/ROADMAP.md`.
