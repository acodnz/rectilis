# The C and C++ API

`rectilis-capi` exposes the query engine as a C ABI, with a header-only C++ wrapper over it. It is
the same engine the CLI and the viewer use, and the same index files.

- **`crates/rectilis-capi/include/rectilis.h`** is the reference. It is **generated** from the Rust
  source by `scripts/gen-capi-header.sh`, so its documentation cannot drift from the code;
  `scripts/check.sh` regenerates it and fails if the committed copy differs. Do not edit it.
- **`crates/rectilis-capi/include/rectilis.hpp`** is written by hand, because what it adds is what C
  has no way to say: a handle that closes itself, a failure that cannot be ignored, and a callback
  that can be a lambda. What each call *means* stays in `rectilis.h`. A `std::string` holding a
  NUL is refused with `rectilis::Error` (`invalid_argument`) before it reaches C, which would read
  only what comes before the NUL: a name cut short, or another file than the one named.

## Building

```
cargo build --release -p rectilis-capi
```

That writes `target/release/librectilis.a` and a shared library beside it. Compile against the
header directory and link the static library:

```
cc -std=c11 -I crates/rectilis-capi/include my.c target/release/librectilis.a \
   -framework CoreFoundation -framework Security -o my          # macOS
cc -std=c11 -I crates/rectilis-capi/include my.c target/release/librectilis.a \
   -lpthread -ldl -lm -o my                                     # Linux
```

`crates/rectilis-capi/tests/c/smoke.c` and `smoke.cpp` are working programs that do this;
`scripts/capi-smoke.sh` builds and runs both.

## What it covers

Open an index (building it if there is none), ask what the file is, list its cells and its top
cells, find a cell by name, read a cell's box, ask how much a cell holds per layer without reading
it, walk every polygon of a region, compare two files - by either boolean engine - check a cell
against geometric rules, compare two runs of those checks, and hand a place to a person as a view
document or a list of views, found by name or by any box another call returned. That is the
narrow surface: the
engine's Rust crates expose a great deal more, including the index format's internals, and this is
what a client is promised instead.

Every entry point here is held to having something behind it in Python, or a written reason why a
Python caller needs none, by `scripts/check-surface-parity.py`. That direction was added on
2026-11-03 because it is the direction new work arrives from: the connected pieces of a region,
a file's top cells and the run-to-run comparison each landed on this surface first and reached
Python afterwards. The reasons are families more often than single calls - freeing a handle,
counting what a list already carries, stepping through what Python hands over whole, reading an
error that is an exception there - and `docs/python.md` says what the check does from the other
side.

`rectilis_query_polygons` takes an `exact` flag, and it is worth knowing which kind of caller you
are. A placement carries a database unit onto a database unit only when its turn is a quarter of a
circle, its magnification a whole number and its displacement whole; forty-five degrees multiplies
every coordinate by the square root of two, and a magnification of 1.5 is no better. Where it
cannot, the engine rounds by up to half a unit and reports that it did. With `exact` set, the call **fails after
delivering the polygons**, naming the cells that rounded; a caller measuring with the result wants
that, and a caller drawing a picture passes `false` and never thinks about it. It does not ask for
a better answer: there is none to compute, the format having no coordinates between grid points.
`rectilis_diff_summary` carries the same fact as `rounded_cells`, which is where this surface already
said it.

One sharp edge, and it is the honest end of a promise rather than a bug: the engine reports its
rounding at the **end** of a walk, so a walk your callback stopped early has not been told whether
it rounded. With `exact` set, such a call **fails** saying the question could not be answered - not
that the answer was rounded, which may well be false. If you stop early and need to know, ask about
a smaller region and read all of it.

## What the file holds, and what it calls it

Everything that takes a layer takes numbers, and everything that takes a cell takes an id, so a
caller needs a way to learn both. The seven walks hand each item to a callback and return `false`
from it to stop:

```c
static bool each_layer(void *user, uint64_t layer, uint64_t datatype) {
    printf("%llu/%llu\n", (unsigned long long)layer, (unsigned long long)datatype);
    return true;
}
rectilis_layers(index, each_layer, NULL, &err);
```

A list and not a count with an index, because the layers come from a section of the index that is
read whole: a count and a per-index call would read it once for each layer.

`rectilis_layer_names` calls once per OASIS LAYERNAME record, with the name, the inclusive ranges and
a `text` flag. No calls at all for GDSII, which carries no layer names, and for an OASIS file with
none - that is the answer, and the call still returns true. The flag is not decoration: it says
whether the ranges are a layer and datatype or a **textlayer and texttype**, so a caller mapping a
name onto geometry has to skip those or it will read a layer no shape is on.

`rectilis_layer_name` answers for one key, as a string to free with `rectilis_string_free`. It writes
null and returns true when the file names nothing covering the key, which is an answer rather than
a failure - the C++ wrapper gives that as `std::nullopt` rather than an empty string, so the two
cannot be confused.

`rectilis_properties` calls once per property of a cell, its own first with `element` -1 and then
each element's with the element's place among the cell's shapes, texts and instances in file order;
`rectilis_file_properties` does the same for the file's own, and `rectilis_property_count` counts
them all. A value is a `rectilis_property_value` whose `kind` names the field that holds it; text
and bytes are a pointer and a length, valid for the call only. A GDSII property is named
`S_GDS_PROPERTY`, the attribute number then the value's bytes.

`rectilis_labels` walks the text labels of a cell, bounded by a box or by nothing. A label is how a
layout says what a net or a pin is called.

`rectilis_top_cells` walks the cells nothing else places, and is the fourth of these walks for the
same reason the first is: a caller needs a cell id before anything else here will take one.
`rectilis_top_cell` is the call for the common file with exactly one, and on a file with several it
fails - there being no one answer - so this is where that caller goes next. Until 2026-11-02 there
was nowhere: the failure named a count and told the caller to name a cell instead, which needs a
name they had no way to get. A cell nothing places and nothing is in is a top cell too, and
`rectilis_cell_bbox` gives it no box, which is an answer and not a failure. In C++ the two are
`Index::top_cell`, which throws, and `Index::top_cells`, which returns a vector.

`rectilis_cells` walks every cell, not only the ones nothing places. The ids are the index's own and
nothing promises they run from zero, so this is a walk rather than a range built from
`cell_count`; and until 2026-11-03 it was the missing step that made the two calls below
unreachable for any cell a caller could not name.

`rectilis_cell_layer_counts` and `rectilis_cell_layer_totals` say how much a cell holds **without
reading it**, from counts the index stores. The pair is deliberate, because the two numbers answer
different questions and either is the wrong answer to the other - they are the **record count** and
the **hierarchy total** of `GLOSSARY.md`:

```c
static bool add_stored(void *user, uint64_t layer, uint64_t datatype, bool text,
                       uint64_t records, uint64_t expanded) {
    (void)layer; (void)datatype; (void)text; (void)expanded;
    *(uint64_t *)user += records;              /* what the file stores */
    return true;
}
rectilis_cell_layer_counts(index, cell, add_stored, &stored, &err);
```

`rectilis_cell_layer_counts` is one cell's own definition: `records` is how many records it holds and
`expanded` how many that is once every repetition **inside** it is counted. Neither looks below the
cell, so these added up over `rectilis_cells` give the file's size in records.
`rectilis_cell_layer_totals` is what the hierarchy at a cell holds, counting a placed cell once per
placement - how many shapes a chip has rather than how many a file stores. A cell placed eight
times contributes its shapes eight times there and once here, and a top cell that only places
others stores nothing at all while its hierarchy holds everything. Both are computed from stored
counts, so neither reads geometry - though the hierarchy total is one pass over the cells below
the one asked about, per call, so asking it of every cell of a deep file pays that each time. The
alternative was `rectilis_query_polygons` over a whole cell,
which reads the file for a number the index already carries. In C++ they are `Index::cells`,
`Index::layer_counts` and `Index::layer_totals`, returning vectors of `LayerCount` and `LayerTotal`.

`rectilis_cell_rows` is the cell list under a top, as the viewer's cells panel shows it: one call
of the callback for each cell the top's hierarchy reaches, with its name, its box's area (a
`double`, exact up to 2^53), its placements under the top, repetitions counted, and its own
shapes, sorted by `RECTILIS_CELL_ORDER_NAME`, `_AREA`, `_PLACEMENTS` or `_SHAPES`. In C++ it is
`Index::cell_rows`, returning a vector of `CellRow`.

`rectilis_cell_info` is the same kind of question about the cell itself rather than per layer, and
writes an `rectilis_cell_figures`:

```c
rectilis_cell_figures f;
rectilis_cell_info(index, cell, &f, &err);
/* f.shape_records, f.text_records, f.instance_count, f.depth_below, f.ghost */
```

The records are the record count across every layer at once. The other three had no route through
this ABI at all: how many placements a cell holds, how far the hierarchy goes below it, and whether
it is a cell something places and nothing defines - which therefore holds nothing, and which the
build counts as a cell of the file like any other. `rectilis stats` reported them and a caller who
wanted them had to run the command and parse its JSON. The file-wide placement and ghost counts
that command prints are these summed over `rectilis_cells`, which is how it arrives at them too, so
there is no separate call for them.

The struct is named apart from the call because C has one namespace for a type and a function, and
`rectilis_cell_info` is the better name for the call. Whether the index tiled the cell is
deliberately absent: that is a property of how the cell was stored rather than of what the file
holds, and a windowed read already uses the tiles where they exist. In C++ it is `Index::info(cell)`
beside `Index::info()`, which is the same question about the file.

The command line answers the same situation differently, and deliberately: its error **names** the
top cells, up to ten of them, because a person reading a terminal wants to see the names and type
one. A library hands back ids and lets the caller decide, so the message here gives the count and
names the call, and nothing is truncated.

## The geometric operations

An `rectilis_region` is an area of the plane: what a merge or a boolean operation comes to. Its area
and perimeter are exact however it was arrived at, and `rectilis_region_rings` is how it becomes
shapes again.

```c
rectilis_region *metal = rectilis_merged_layer(index, top, 1, 0, NULL, &err);
uint64_t area = 0;
rectilis_region_area(metal, &area, &err);

rectilis_region *thin = rectilis_region_narrower_than(metal, 140, &err);   /* the width rule */
rectilis_region *tight = rectilis_region_gaps_narrower_than(metal, 140, &die, &err);
rectilis_region_rings(thin, each_ring, user, &err);                      /* the outline */

rectilis_components *places = rectilis_region_components(thin, &err);      /* pieces, not rectangles */
for (size_t i = 0; i < rectilis_components_count(places); i++) {
    const rectilis_region *piece = rectilis_components_at(places, i, &err); /* borrowed, not freed */
    rectilis_region_area(piece, &area, &err);
}
rectilis_components_free(places);

rectilis_region_free(thin);
rectilis_region_free(metal);
```

`rectilis_merged_layer` is where these are meant to be used: on a layer of an indexed file, bounded
by a region. `rectilis_merge` and `rectilis_boolean` take a caller's own polygons in a flat form -
every coordinate in `xy`, x then y, and `ring_points[i]` the number of points in ring `i`.

`rectilis_region_components` is what turns a rule's answer into a count of places rather than a
count of rectangles: a region is held as rectangles that tile an area, so `rectilis_region_rect_count`
would report one too-narrow channel as two or three. A piece is itself an `rectilis_region`, so every
`rectilis_region_*` call works on it, and it is **borrowed** - the handle frees the pieces, and a
caller frees the handle. Connected as closed sets: two parts meeting at a single corner are one
piece. `rectilis_oct_region_components` is the same for the other engine, where a piece and a ring
part company: two diamonds meeting at their tips are one piece with two rings.

In C++ the same thing is `rectilis::Region`, which closes itself and throws on failure:

```cpp
const rectilis::Region metal = index.merged_layer(top, 1, 0);
if (!metal.narrower_than(140).empty()) { /* the width rule is broken somewhere */ }
for (const rectilis::Points &ring : metal.rings()) { /* ... */ }

const rectilis::Components places = metal.narrower_than(140).components();
for (const rectilis::Region &piece : places) { /* borrowed: a reference, never a copy */ }

for (const rectilis_rect &r : metal.rects()) { /* the rectangles it is held as */ }
const rectilis::Region elsewhere = metal.without(index.merged_layer(top, 2, 0));
const rectilis::Region corner = metal.clipped(rectilis_rect{0, 0, 1000, 1000});
```

A piece is read through a reference because the `Components` owns it: `auto piece = places.at(0)`
does not compile, which is the point.

`rects`, `without` and `clipped` reached the C++ class on 2026-11-02; the C ABI and Python had
carried all three since they were written. `rect_count` without `rects` was the worst of the
three, since a C++ caller could learn that an answer was held as seven rectangles and never see
one of them. The wrapper is now checked rather than audited: `scripts/capi-smoke.sh` fails if any
C entry point is missing from `rectilis.hpp`, which is how a hole like that gets noticed on the day
it opens rather than months later.

Everything here is exact and rectilinear. A polygon with a diagonal edge is refused, naming which
operand and which polygon, because this engine takes rectilinear geometry only; the octilinear one
below is the one that takes it. `rectilis_region_transformed` takes multiples of 90 degrees and
whole-number magnifications, and refuses anything else: a quarter of a turn is a region and an
eighth is a diamond.

## Geometry at forty-five degrees

`rectilis_boolean_oct` is the other engine. It takes octilinear operands - every edge horizontal,
vertical or at forty-five degrees - in whole database units, and gives an `rectilis_oct_region`.
Anything at another angle is still refused, since that is curvilinear data and a separate problem.

```c
const int64_t diamond[] = {10, 0, 0, 10, -10, 0, 0, -10};
const size_t ring_points[] = {4};
rectilis_oct_region *r = rectilis_boolean_oct(diamond, ring_points, 1, NULL, NULL, 0,
                                          RECTILIS_BOOL_OP_OR, &err);
uint64_t eighths = 0;
rectilis_oct_region_area_eighths(r, &eighths, &err);          /* 1600: two hundred square units */

uint64_t orthogonal = 0, diagonal = 0;
rectilis_oct_region_perimeter(r, &orthogonal, &diagonal, &err);   /* 0 + 80 * sqrt(2), in halves */

rectilis_rect box;
rectilis_oct_region_bbox_halves(r, &box, &err);               /* -20,-20 to 20,20: halves again */
const rectilis_rect right = {0, -10, 10, 10};                 /* the box a clip takes is whole */
rectilis_oct_region *half = rectilis_oct_region_clipped(r, &right, &err);
rectilis_oct_region_rings(r, each_ring, user, &err);          /* the outline, in halves */

rectilis_oct_region_free(half);
rectilis_oct_region_free(r);
```

Three units, none of them an oversight. Two diagonal edges with integer endpoints meet at a *half*
database unit, so coordinates are doubled and every vertex of a decomposition stays exact: the
outline, the perimeter, the box and the trapezoids are all in halves, while the operands and the
box a region is cut to are in whole units. The area is a whole number of **eighths** of a square
unit - a triangle one unit on a side covers half of one - so an engine reporting whole units could
only round. And an octilinear perimeter is `a + b * sqrt(2)`: since 1 and `sqrt(2)` are independent
over the rationals the pair is unique, so nothing is lost by keeping it a pair, and only an
approximation could make it one number. In C++ that pair is `rectilis::Perimeter`, whose
`approximately()` is that approximation and is yours to ask for.

The `at` rect handed to `rectilis_oct_layer_fn` is the exception to all of this: it is in **whole**
database units, being the difference's own box rounded outward from halves, and it is the one thing
here whose name cannot say so.

`rectilis_diff_oct` compares two files by that engine, so a layer the default one would refuse is
answered instead. It does not help with `rounded_cells`: a placement turned by other than a right
angle has its geometry rounded onto the grid by the query, before either engine sees a polygon, so
choosing this one changes nothing about that. It has a summary struct and a layer callback of its own -
`rectilis_oct_diff_summary` and `rectilis_oct_layer_fn` - whose area field is called `area_eighths`.
The same shape as the rectilinear pair, and separate types for one reason: a field called `area`
holding eighths would be eight times what every reader of the other struct expects, and nothing in
the struct would say so. C has no way to keep two units apart but the name, so the name is where
the unit is kept.

A `sliver` above zero works with it, and keeps its meaning: what is more than `2 * sliver` across
in both axes survives. That is not the same as coming back unchanged - a rectangle does, because
shrinking and growing a box are inverse, and a diamond does not, because its tips are genuinely
thinner than the rule.

The rules come with it. `rectilis_oct_region_grown`, `_shrunk` and `_opened` for sizing;
`_at_least_wide` and `_narrower_than` for the width rule, `_gaps_narrower_than` for spacing and
`_not_enclosed_by` for enclosure; `_without` and `_translated` besides. The width rule on a diamond
is the question no rectilinear engine can answer about that shape: the largest axis-aligned square
inside `|x| + |y| <= 10` has side 10, so the rule holds somewhere up to `width = 10` and nowhere at
11, and what a box fits in plus what it does not is the whole region.

`_gaps_narrower_than` is the one of these that can refuse. Its box *is* the universe rather than a
selection, so a box past the engine's bound is clamped and the clamp can change the answer - but
only within `space - 1` of a side it moved, because a point's answer depends only on the set that
near it. So the whole world is answered, a box near the bound with geometry beside it is refused,
and nothing in between is quietly wrong.

`rectilis_oct_region_transformed` takes a right angle, a mirror and a whole magnification of one or
more, and is exact: each of those carries a forty-five degree edge onto a forty-five degree edge
and a half unit onto a half unit. It is not a relabelling of corners - a decomposition into
trapezoids with *vertical* sides is not one when the sides are horizontal - so the region is
re-swept, which is why this call arrived after `rectilis_region_transformed` rather than with it.
Anything else is an error that says why, including a magnification of zero, which is not read as
one: `rectilis_region_transformed` used to do that and now refuses it too, so the two do not disagree
about the same argument. `_translated` is the transform that needs no re-sweep.

`rectilis_oct_region_rounded` hands over the region on the **whole-unit** grid, one part at a time
through the same callback shape as `_rings`: a superset when `outward`, a subset otherwise. It is
the one operation here that is not exact, and it exists because a file cannot be - a vertex of this
region can sit on a half unit and no file holds a coordinate between two units. Write both and the
exact region is between them. The outward parts overlap where they grew into each other, so take
their union and not their sum, and every slope survives, so `rectilis_boolean_oct` reads back what
you wrote.

In C++ the whole of this is `rectilis::OctRegion` and `Index::diff_oct`, which close themselves and
throw.

### Comparing some layers

`rectilis_diff_options` carries `layers`, a pointer to `layer_count` pairs of `layer, datatype`, and
null for every layer either file holds. The layers left out are never read, so comparing the
metals costs the metals rather than trimming a whole-file answer. A zeroed options struct asks for
every layer, which is what a caller that does not know about the field gets.

A pointer with `layer_count` of zero is **refused** with `invalid_argument`, as an empty list is on
every surface. It asks for no layers, which would compare nothing and report clean, and "no layers"
is what a caller most easily writes when meaning "every layer". The C++ wrapper's
`DiffOptions::layers` is a `std::optional` of a vector: no value (`std::nullopt`, the default) asks
for every layer, by the same null, and an empty vector (`layers.emplace()` or
`layers = std::vector<std::pair<std::uint64_t, std::uint64_t>>{}`) passes a pointer with no pairs,
so `diff` and `diff_oct` throw `rectilis::Error` with `invalid_argument`. Beware `layers = {}`:
braces assigned to a `std::optional` reset it to no value, so that asks for every layer and is
not refused.

**Migrating from an earlier version.** `DiffOptions::layers` used to be a plain vector, and an empty
one, the default, asked for every layer. Code that left it alone still compares every layer, now by
`std::nullopt`. Code that wrote `options.layers = {}` to mean every layer still gets every layer,
since that resets the optional. Code that called `options.layers.clear()` no longer compiles, and
code that assigned an empty vector variable now gets that `invalid_argument`: reset it with
`options.layers.reset()` or `options.layers = std::nullopt` instead. Code that filled it with pairs
compiles and works as it did, since a vector assigns to the `std::optional`; code that read it as a
vector (`options.layers.size()`, a range `for`) reads `*options.layers` after checking it holds one.

## The checks

The rule operations above answer about a region you already have. `rectilis_check` answers about a
whole cell: it walks the area, reads each layer with the halo its rule needs, and hands back a
handle holding one finding per violation, however large or oddly shaped.

```c
rectilis_rule rules[2];
rules[0] = (rectilis_rule){RECTILIS_RULE_KIND_SPACE, 1, 0, 0, 0, 50};
rules[1] = (rectilis_rule){RECTILIS_RULE_KIND_ENCLOSURE, 1, 0, 2, 0, 30};

rectilis_findings *found = rectilis_check(index, top, rules, 2, NULL, 0, 0, &err);
if (found == NULL) { /* err */ }

for (size_t i = 0; i < rectilis_findings_count(found); ++i) {
    char *rule = rectilis_finding_rule(found, i, &err);     /* rectilis_string_free */
    uint64_t area = 0;
    rectilis_rect at;
    rectilis_finding_area(found, i, &area, &err);
    rectilis_finding_bbox(found, i, &at, &err);             /* false: it has no points */
    rectilis_finding_rings(found, i, each, user, &err);     /* its own outline */
    rectilis_string_free(rule);
}
rectilis_findings_free(found);
```

`rectilis_rule` is a tagged struct and not a union: `kind` says which of the six it is, `layer` and
`datatype` name the layer it is about, `by_layer` and `by_datatype` are read only for an enclosure
rule, and `units` is the distance - or, for `RECTILIS_RULE_KIND_AREA`, an area in **square** database
units, or, for `RECTILIS_RULE_KIND_PERIMETER`, a length of boundary. A union would be the Rust type's shape and would make this
harder to declare from a language that is not C, which is most of the languages that call a C ABI.
Nothing is expanded: the pair is exactly the layer asked about, where `rectilis check --space 1:50`
on the command line expands a bare layer over the datatypes an index holds.

`over` may be null for the cell's own box. `region_side` is the side of the squares the area is cut
into, which bounds the memory the walk takes and never changes the answer; zero lets each rule
choose one from the area and its own reach, never under twice that reach, since a region narrower
than the reach is nearly all halo. `limit` stops the walk after that many violations, zero meaning
no limit.

`rectilis_findings_summary` fills an `rectilis_check_summary`: how many rules were walked, how many
violations, over how many regions, how many were fused back together across a region cut, the box
that was checked, whether a limit stopped the walk, and whether the answer is clean. A clean
verdict is only of the box, which is why the box is in the summary rather than left to the caller
to remember. `stopped` is what makes a short answer honest - without it a caller cannot tell a
layout with one violation from a limit of one.

Two things worth saying plainly. A cell that keeps every rule gives an **empty handle, not null**:
nothing found is an answer, and only a failure is null. And this surface **holds every finding**,
where `rectilis check --findings` writes a line per finding as it goes and reports only the count;
`limit` is the bound on that, and a caller who needs a die's worth of violations wants the command
line and its JSON Lines.

A rule measuring less than two units is refused with a message rather than answered with nothing:
nothing that is not touching is closer than that, so such a rule is kept by every layout there is,
and an empty answer would read as the rule being kept. An area rule is held to the same floor of
two for its own reason - the smallest shape this grid can hold is one unit by one - and is refused
with a message that says so. A rule about a layer the index does not hold is kept and not refused:
nothing on an empty layer is too close to anything.

`RECTILIS_RULE_KIND_AREA` **reaches** much further than the distance rules, and that is the one
thing a caller has to know. Every rule has a reach beyond which nothing can change its answer,
which is what lets a region be read with a halo of the reach; for a clearance, a width and an
enclosure that reach is the rule's own distance. An area is a property of a whole shape, so no bounded
neighbourhood can tell you what it is - but the rule asks only whether the area is *under* a
number, and that is local: a connected shape spanning `n` units holds at least `n` square units, so
a shape reaching the rule's own area past a region keeps the rule. The reach of an area rule is
therefore its own `units`, `over` needs no special case, and `region_side` is the knob that matters
- zero chooses at least twice the reach for you. An area rule is measured on the merged layer, so
two abutting rectangles are one shape, and a hole does not count towards the area.

`RECTILIS_RULE_KIND_ENCLOSED_AREA` asks that last question on its own: how much area a **hole** must
hold, a hole being a void the merged layer encloses. Its reach is its own area for the same reason,
and the same lemma, applied to the layer's complement. In C++ the two are `rectilis::Rule::area` and
`rectilis::Rule::enclosed_area`.

`RECTILIS_RULE_KIND_PERIMETER` asks how long a shape's boundary must be, holes counted. It is on
purpose not a foundry rule - the public library-exchange format has no keyword for a minimum
perimeter, a boundary being something a rule deck measures rather than something a place-and-route
tool honours - and it is not the area rule in other units: an area ranks a shape by extent times
width, a boundary by extent, so it clears a long thin sliver and reports a short stub however
wide. Its reach is **half** its `units`, the only rule whose reach is below its own figure,
because a connected shape's boundary is at least twice its box's width plus height.
`rectilis_finding_perimeter` gives the boundary it was judged on, beside `rectilis_finding_area`, for
a finding of any rule.

In C++ this is `Index::check`, returning an `rectilis::Findings` that closes itself, with
`rectilis::Rule::space`, `::width`, `::enclosure`, `::area`, `::enclosed_area` and `::perimeter` to
build the rules
and
`Findings::at(i)` to take one finding whole.

### What an edit did: two runs compared

`rectilis_findings_compare` takes two runs of `rectilis_check` over the same design, earlier first,
and answers what the edit between them fixed, broke and left alone.

```c
rectilis_places *places = rectilis_findings_compare(before, after, 0, &err);
for (size_t i = 0; i < rectilis_places_count(places); ++i) {
    rectilis_place said;
    rectilis_place_info(places, i, &said, &err);
    if (said.change == RECTILIS_CHANGE_NEW) {
        /* What the edit introduced: the one kind that should fail a gate. */
        size_t at = 0;
        rectilis_rect where;
        rectilis_place_after(places, i, 0, &at, &err);
        rectilis_finding_bbox(after, at, &where, &err);
    }
}
rectilis_places_free(places);
```

The answer is per **place** in the design and never per row of either run, because this field has
no identity for a violation that survives an edit: a checker numbers its findings per run, and the
numbers move when anything moves. Two findings are the same place when they are of the same rule
and their geometry overlaps - by area, so that two violations sharing only an edge stay two places
rather than chaining a layer into one. Overlap is not a pairing, so a place is a connected group of
what overlaps what, and `rectilis_place_info` writes a count for each side rather than one finding
each: an edit can split one violation into two or join two into one, and then the two runs do not
agree on how many violations a place holds. `RECTILIS_CHANGE_CHANGED` - broken in both runs and the
geometry differing - is the one a row join cannot produce at all, and it is why the comparison is
geometric.

`rectilis_place_before` and `rectilis_place_after` give the findings themselves, as **positions in the
two handles that were compared**. The places handle holds no geometry of its own, so both runs must
outlive it for those positions to be read, and freeing it frees neither. A side with nothing in it
has nothing to name: asking a place the edit introduced for an earlier finding is an error with a
message, not a zero.

`tolerance` is how far a violation may have moved and still count as the same place, in database
units, for a design whose cells shifted between the runs. It is spent once rather than once on each
side, and it decides what *matches* and never what counts as unchanged - a place matched only
because of it is `RECTILIS_CHANGE_CHANGED`, the geometry not being the same. The call fails on a
finding whose own geometry is not rectilinear, which is the refusal the rules make.

`rectilis compare` on the command line is this answer from two findings files that
`rectilis check --findings` wrote, which is the form to reach for over stored artefacts long after
the layouts have gone; this call is the same answer for a caller that already holds both runs, with
no file between them. In C++ it is `Findings::compare(later, tolerance = 0)`, returning an
`rectilis::Places` that closes itself, with `Places::at(i)` to take one place whole.

## Handing a place to a person

A place a C program finds is handed over as a view document, which the viewer opens and `rectilis
render --view` draws ([view.md](view.md)), or as an entry of a list of views. Both are written by
the code the command line writes them with, so the bytes are the same on every surface.

```c
rectilis_located *found = rectilis_locate(index, NULL, "io_in[10]", &err);
rectilis_found place;
rectilis_located_at(found, 0, &place, &err);
rectilis_view *view = rectilis_view_of(index, NULL, place.window, false, &err);
rectilis_view_write(view, "pin.view.json", &err);
size_t entry = 0;
rectilis_view_list_add("review.views.json", view, "io_in[10]", NULL, &entry, &err);
rectilis_view_free(view);
rectilis_located_free(found);
```

`rectilis_locate` reads a point, a box, a cell's name or a text label as the viewer's Go to field
does, and lists every place, placements before labels, each with the window it is shown in;
`rectilis_located_name` gives a placement's cell name or a label's text, and
`rectilis_located_truncated` says the search stopped at a hundred of a kind. `rectilis_view_of` with
`frame` set turns any box into a view framed as the viewer frames a finding, so a finding's box
from `rectilis_finding_bbox` becomes a view with no call of its own. `cell` is a pointer that may be
null for the file's one top. A list is built in memory with `rectilis_view_list_new` and
`rectilis_view_list_append`, or added to on disk with `rectilis_view_list_add`, which several
writers may call at once. They wait for each other on a lock file, `.<list name>.lock` beside the
list, which an add leaves there for good, even one refused for what it found at the path: removing
it would let two writers lock different files of one name. Delete it only when nothing is adding to
the list. `rectilis_view_read` refuses a list and `rectilis_view_list_read` a view,
both as `invalid_input`. In C++ these are `Index::view`, `Index::locate` and the classes
`rectilis::View` and `rectilis::ViewList`, which close themselves.

## The width or the gap at a point

`rectilis_measure_at` is the width of a layer at a point inside it, or the gap at a point outside,
with the two edges that face each other across it: the engine's `measure_at`, which Python and
`rectilis measure` call too, and whose search the viewer's `W` runs over its source.

```c
uint64_t metal[2] = {68, 20};
rectilis_measured *m = rectilis_measure_at(index, NULL, 120, 40, metal, 1, NULL, NULL, &err);
rectilis_edge_pair pair;
if (rectilis_measured_count(m) == 1 && rectilis_measured_at(m, 0, &pair, &err)) {
    /* pair.kind is RECTILIS_PAIR_KIND_WIDTH or _GAP, pair.distance the width or gap, and
     * pair.first and pair.second the two edges, each a box with no area along one axis. */
}
rectilis_measured_free(m);
```

The metric is the rules' own: the side of the widest square that lies in the layer (or in its gaps)
and covers the unit square up and right of the point, so a width `d` is where `narrower_than(d + 1)`
holds that square and `narrower_than(d)` does not. Each edge is cut to the square the answer was
read in, which reaches past the point by more than the distance on every side (at least 1,024
database units, or the reach when that is less), so an edge that runs on past it is given only as
far as that square. One pair per layer, widths first; `rectilis_measured_unmeasured_at` lists a
layer asked for that could not be measured, `RECTILIS_UNMEASURED_WHY_OFF_AXIS` for a slanted edge
near the point and `_BEYOND_REACH` for a width or gap past `*reach` (null for the default, 2^17
database units). A reach of 0 is refused as `invalid_argument`, as it is from Python and the command
line: it would look for nothing. Null `layers` measures every layer with a shape within 1,024
database units of the point, and a list of none is refused; null `depth` counts every level. The
polygons one look reads are held to an eighth of the memory budget the index was opened with, and
past it the call fails with `budget_exceeded`. In C++ it is `Index::measure_at`, which returns the
pairs and the layers not measured as two vectors.

## The four rules of the boundary

These are what the ABI is careful about, and what a caller can rely on:

- **No panic crosses it.** Every entry point catches one and reports it as an error.
- **Every pointer is checked.** A null where one is not allowed is an error, never a dereference.
- **Nothing is freed twice or by the wrong allocator.** What the library hands out is released by
  the matching `rectilis_*_free`.
- **An out parameter is written only on success.** Ignore the return value and read the output, and
  you get what you had, not something half built.

And one rule the other way, which the library cannot keep for you: **a callback must not panic or
throw into C.** Rust aborts the process rather than let a panic unwind out of an `extern "C"`
function, and there is no frame of ours in between. The C++ wrapper does this for you - it catches,
holds and rethrows once the call has returned - so a lambda may throw. From C, return `false` and
carry the reason yourself.

## Writing a layout: recipes

`rectilis_apply` runs a recipe ([recipe.md](recipe.md)), given as its JSON text, and returns the
report as JSON, a string the caller releases with `rectilis_string_free`: read one or more
layouts, merge them, flatten, rename, map layers, transform, prune or clip them, and write one
layout. It is the one call that writes a layout, the same as `rectilis.apply` in Python and
`rectilis apply` on the command line, and `rectilis::apply` in C++ returns the report as a
`std::string`. Relative paths are taken from the working folder; `memory_budget` 0 is the default.
Null on failure, and the output is not written: a recipe that cannot be run, an output that would
replace an input, or a layout there the recipe does not let it replace, is `invalid_argument`,
refused before any index is opened or built. A failure later in the run, a cell an operation
names that is not there among them, leaves the index of each input it built beside the input.

```c
char *report = rectilis_apply(
    "{\"inputs\": [{\"path\": \"chip.gds\"}],"
    " \"ops\": [{\"op\": \"flatten\"}],"
    " \"output\": {\"path\": \"flat.oas\"}}",
    0, &err);
```

## Errors

A call that can fail takes a final `rectilis_error**`. On failure it returns `false` (or null) and
writes an error there; read it with `rectilis_error_message` and release it with `rectilis_error_free`.
Passing null for that parameter is allowed and drops the error. In C++ every failure throws
`rectilis::Error`.

The message is for a person. What a caller compares is `rectilis_error_code`, a stable name such
as `unknown_cell`; `rectilis_error_exit_code` is the number the command line exits with for the
same failure, and `rectilis_error_limit` fills a `rectilis_limit` when the failure is a limit that
was passed: its `name` and the value it had (`limit`), what the work needed (`need`, with
`need_at_least` set when that is a floor) and the memory budget to pass instead (`suggested`). The
engine does not always know the last two, so read `need` only when `has_need` is set and
`suggested` only when `has_suggested` is. `rectilis::Error` carries the same as `code()`,
`exit_code()` and `limit()`, with `need` and `suggested` as `std::optional`. The codes, their exit
codes and the limit names are one table for the command line, Python and C, in
[errors.md](errors.md).

The `memory_budget` of `rectilis_index_open` is the command line's `--memory-budget`, held to the
same least value: under 64 MiB, other than 0 for the default, the open fails with
`memory_budget_too_small` whether or not the index has to be built, so the same budget gets the
same answer from every surface and from a second open as from the first. A message names the
memory budget and never a command line option. The flat queries (`rectilis_query_polygons`,
`rectilis_labels` and `rectilis_merged_layer`) decode within the handle's budget as `rectilis clip` does within
`--memory-budget`: a walk that would hold more instance blocks at once than a quarter of it (at
least 64 MiB) fails with `held_over_budget` before the query runs, and a block or a record too big
for its share fails with `budget_exceeded`, here as there.

## Threads

An `rectilis_index*` may be read from several threads at once; the engine's own parallelism is inside
a call. Do not close a handle while another thread is using it.
