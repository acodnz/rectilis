# rectilis

A layout query engine over a persisted on-disk index of a GDSII or OASIS file, and the clients
that draw from it: the viewer, `rectilis render`, and later diff, density and the SQL front end.

## Language

**Index**:
The persisted on-disk form of a layout file that every query reads. Built once, never edited.
_Avoid_: database, cache (for the index itself)

**Query**:
One request for what a region of a cell holds at a level of detail, answered as a stream of
events: shapes, texts, and summaries.

**Depth**:
How many levels below the top cell a view opens placements: 0 is the top's own shapes with the
placements it makes cut off. The user sets it; the zoom never changes it.
_Avoid_: stop level, hierarchy level (other tools' names, with other numbering)

**Depth cut**:
A placement not opened because it is at the depth. Drawn apart from a summary - its own colour,
lighter as well as cooler, washed flat rather than shaded by coverage, and outlined however many
copies it stands for - because it is there by the user's depth, not because it is too small, and a
key press opens it where a zoom will not.

**Cut reason**:
Why a placement came back as a box instead of being descended into, carried on the CellBox: the
depth cut, a cycle, the level of detail, or a preview with no shapes for the cell. The four look
alike on the screen and open in different ways, so the box says which one it is. Where more than one
holds, the reason reported is the one still true after the others would have been answered.
_Avoid_: box kind, box type

**Cycle**:
A cell that places itself, directly or through a chain of placements. Only a preview meets one: a
built index is checked for cycles, and walking one would not end.

**Preview box**:
A box a preview reports for a cell it holds no shapes for: it has not read the cell, or it read it
and the cache cannot keep what it found. Not a summary, and no zoom opens it. A later generation
may fill it in and may not, and the preview cannot tell which when it reports the box.

**Level of detail**:
The pixel size below which a query summarises content rather than delivering its shapes.

**Summary**:
What a query delivers for content below the level of detail: a CellBox, a Density or a Coverage
grid. A summary is drawn by its coverage, not by its shapes.

**CellBox**:
The summary of copies of one cell, or of the placements under one node of a cell's instance
tree: a box, how many placements it stands for, the area they cover, and the cut reason.

**Density**:
The summary of one layer's shapes below the level of detail inside a box: how many and how much
area they cover.

**Covered area**:
The area a summary's content takes, in output units. For copies of a cell it is the number of
copies times the area of one copy; for a node it is the sum the index recorded.

**Coverage**:
The fraction of a summary's box its covered area fills, clamped to one. Coverage fixes how
strongly a summary is drawn, the same way in every client.
_Avoid_: alpha, opacity (those are what a renderer turns coverage into)

**Preview**:
What the viewer draws from while the index is still being built: a snapshot of the skeleton.
The viewer treats the preview and the index as two sources of the same answers.

**Tile**:
The unit the viewer queries and draws, keyed by level and position; one query per tile.

**Band**:
The rows of a rendered picture that `rectilis render` draws from one query.

**Still**:
A picture of a view with every tile built to its end, so it does not depend on timing. The
golden images and the benchmark are stills.

**View**:
A place in a layout written down: the file by its content and its path, a cell, a box that must be
visible, a depth, the layers that differ from their defaults, and the rulers. Never geometry. The
viewer, `rectilis render --view` and the Rust library read the same document (`docs/view.md`), which
is what makes a view something to send rather than a screenshot to describe.
_Avoid_: session, bookmark (a bookmark is a view kept in a list; a session would hold more than a
place)

**Layer table**:
What a layer properties file holds, read into the core: tabs of entries, each a layer or a group
with a look of its own, and the file's own stipples and line styles. A member of a group takes
what its group gives for each field it leaves out. Every surface draws a layer from it through the
same resolution (the slot's default, then the table, then the user's or the view's own changes).
_Avoid_: palette (that is the default colour by slot), style sheet

**Look**:
How one entry of a layer table says a layer is drawn: name, fill and outline colours, stipple, line
style, outline width, and the visible, transparent and selectable flags, each one optional.

**Stipple**:
A bitmap of up to 32 by 32 pixels repeated over a layer's fill, laid from the top left pixel of the
picture, so a window and a rendered picture of the same view fill the same pixels.
_Avoid_: dither pattern (the file format's word), hatch

**Outline** (of a layer):
A line the outline's width across, centred on each edge of a polygon of a layer whose look gives an
outline colour, drawn over every fill at full strength. A polygon under four pixels across on its
longer side has none, and neither has a summary. The look's field is `frame`, the file's word.
_Avoid_: border

**Recipe**:
One file-to-file run written down as JSON: the layouts it reads, each through a layer map and with
a prefix for its cell names, the operations done to what they make together, in order, and the
layout it writes. The command line, Python and C run the same document (`docs/recipe.md`). Nothing
is changed in place, so a recipe has no undo and needs none.
_Avoid_: script, edit (a recipe is not a sequence of edits to an open layout)

**Layer map**:
Where each layer goes on the way into or out of an operation: to one layer (renumbered), none
(dropped) or several (copied), with the layers it does not list kept or dropped. Distinct from the
layer *names* file of `--layer-map`, which names layers and moves nothing.

**Context**:
The chain of placements from a view's top down to the cell it looks into, each named by the cell
placed, where and how it sits, and which copy of its repetition. The cell looked into is drawn in
full colour and the rest of the top dimmed around it. A view's box stays in the top's coordinates.
_Avoid_: descend (the top does not change; the cell is looked into)

**Hidden cell**:
A cell a view does not draw: neither a placement of it nor anything below it, nor a summary that
would stand for them. Hidden by name, so the same view hides it in another revision.
_Avoid_: filtered cell (a layer filter is another thing)

**Cell list**:
Every cell under a top, one row each with its box area, its placements under the top, repetitions
counted, and its own shapes; sorted by any of those or by name.

**Region**:
The result of a boolean operation: an area of the plane held as rectangles that tile it without
overlapping. A region has an exact area and no notion of which shape any part of it came from.
_Avoid_: shape, polygon set (a region has lost the shapes it was made of)

**Slab**:
The vertical strip between two consecutive abscissae of a scanline, inside which the covered
heights of every operand are constant. Boolean operations and the measurements built on them are
computed one slab at a time.

**Octilinear**:
Geometry whose every edge is horizontal, vertical, or at forty-five degrees. The rectilinear
engine refuses it; the octilinear engine takes it exactly, and refuses anything else as
curvilinear data rather than treating it as a harder case.
_Avoid_: diagonal, 45-degree (an octilinear shape need have no diagonal edge at all)

**Octilinear region**:
The result of an octilinear boolean operation: an area of the plane held as trapezoids with
vertical sides that tile it without overlapping. The octilinear counterpart of a Region and
deliberately a separate type, because its area is in eighths of a square unit and its perimeter is
a pair of numbers rather than one.

**Half database unit**:
Half a database unit, held as an integer, which is what an octilinear region's coordinates are in.
Two diagonal edges of opposite slope cross at a half unit, so doubling is what makes every vertex
of a decomposition exact. An octilinear region's outline, perimeter and box are in half units; its
operands and the box it is cut to are in whole ones.

**Area in eighths**:
The unit an octilinear area is exact in: an eighth of a square database unit. A trapezoid between
half-unit abscissae has an area that is a multiple of an eighth of a square unit and no smaller
unit is needed, so nothing rounds. The unit changes and the exactness does not, which is why it is
reported under its own name and never as a count of square units.

**Difference**:
What two layouts do not share, on one layer over one region: the symmetric difference of the areas
they cover there, held as a Region and reported by the area it covers. Empty when the two
agree. A difference is of the layouts, not of the files: the same geometry written with a different
hierarchy is no difference at all.
_Avoid_: delta, mismatch, error (a difference is not yet a fault)

**Suspect box**:
A box where two layouts may differ, worked out from their hierarchies rather than their geometry.
Outside the suspect boxes the two sides are a union of the same pieces in the same places, so a
comparison there can only be empty. The guarantee runs one way: a suspect box says "not shown to
agree", never "differs", so a box kept needlessly costs a comparison and a box dropped wrongly
would cost correctness.
_Avoid_: hot spot, candidate region, dirty box (a suspect box is a bound on where a difference can
be, not a finding)

**Hierarchy skipping**:
Not comparing what two layouts can be shown to share by cancelling off every placement whose cell
has the same fingerprint in the same place. What the cancelling leaves over is what the suspect
boxes are taken from. It changes the work and never the answer.
_Avoid_: pruning, caching (nothing is thrown away and nothing is remembered between runs)

**Sliver**:
A difference so thin that it is an artefact of the grid rather than an edit: one that vanishes when
the difference is shrunk on every side. Width decides it, never area - a one-unit strip a thousand
long holds more area than a small square and is still a sliver.
_Avoid_: noise, artefact (both are judgments; a sliver is a measurement)

**Perimeter**:
The length of a Region's boundary, holes included: the edges that have the region on one side and
not the other. Not the sum of its rectangles' perimeters, which counts every edge two of them
share twice.

**Width rule**:
A least width a shape must have: a region breaks it wherever a box of that width does not fit.
Taken with a box of the rule's own size and not a radius, because a radius takes the same amount
off each side and can only ever express an even width.

**Spacing rule**:
A least gap between shapes. It is the width rule on what the region does not cover, so it needs a
box saying where the world ends: outside any shape the gap is infinite and no spacing rule can be
broken there. That box must stand clear of the shapes by at least the rule, because a box acts as
a shape's edge wherever it runs close to one: a world edge nearer than the rule to a shape's outer
edge turns the strip between them into a gap narrower than the rule, which is a violation the
layout does not hold.

**Enclosure rule**:
A least margin one region must have inside another: broken wherever the first is not that far
inside the second.

**Area rule**:
A least area a merged shape must hold, in square database units: broken by every shape that holds
less. Measured after the merge, because abutting shapes are one shape and the rule is about what
they make together, and a hole does not count towards the area - how large a hole may be is a
different rule in the field, which is the proof that the two are different questions. Its **reach**
is its own area read as a distance, which is why it is a local rule after all.

**Enclosed area rule**:
A least area a **hole** in a layer must hold, in square database units: broken by every hole that
holds less. A hole is a bounded connected component of the layer's complement, and that definition
settles the awkward cases without a special case for any of them - an island sitting inside a hole
is layer and not void, so it does not count towards the hole's area; a notch opening to the outside
belongs to the unbounded component and so is not a hole; and the room around a shape is that same
unbounded component, however small the shape. Separate from the area rule because it is a separate
question, which a real deck shows by giving the two different numbers. Its reach is its own area,
by the same lemma applied to the complement.
_Avoid_: hole rule, void rule (both read as being about a hole's shape rather than its size)

**Perimeter rule**:
A least length a merged shape's boundary must have, in database units: broken by every shape whose
boundary is shorter. Holes counted, a hole's ring being boundary as much as the outline is - which
is the one place this and the area rule disagree about the same shape, a hole taking away area and
adding boundary. Not a foundry constraint, unlike the two area rules: the field has no keyword for
a minimum perimeter because a boundary is something a rule deck measures on a layer rather than
something a place-and-route tool is told to honour. And not the area rule in other units - an area
ranks a shape by its extent times its width, a boundary by its extent, so this clears a long thin
sliver and reports a short stub however wide it is. Its **reach** is *half* its own number, the
only rule whose reach is below its own figure.
_Avoid_: boundary rule (the engine's findings carry rings, so "boundary" is already taken),
minimum perimeter (reads as a keyword the field does not have)

**Reach**:
How far a rule's answer at a point can be changed by geometry elsewhere, and so the halo a region
is read with. It is the rule's own distance for a clearance, a width and an enclosure, the rule's
own *area* for the two rules measured in square units, and *half* the rule's own number for a
perimeter rule, whose lemma gives two units of boundary for every unit of extent. A region narrower
than the reach is nearly all halo, so a walk left to choose its region side never chooses less than
twice the reach.

**Local rule**:
A rule with a finite reach: one whose answer at a point cannot be changed by anything further away
than that. Every rule here is local, which is what lets a walk cut an area into regions, read each
with a halo of the reach, and get the same answer as one pass. The property is the walk's
foundation rather than a convenience, so a rule that lacked it would have to say so.

The direction matters, and it is a property of the method rather than of what has been asked for.
Every rule here is a *minimum* rule, and the lemmas that make them local only work that way round:
they say that a shape reaching the reach past a region **keeps** the rule, so what the walk could
not see whole cannot have changed the answer. Read for a maximum rule the same lemma says such a
shape *breaks* it - which the walk would then know without holding the shape that proves it, so it
could neither report the geometry nor tell one region's sighting of it from the next one's. A
maximum rule is therefore not offered.

An area rule looks like a counter-example and is not, which is worth keeping because it was first
got wrong. An area is a property of a whole shape and abutting shapes are one shape, so no bounded
neighbourhood tells you what a shape's area *is*. But a rule asks only whether the area is **under**
a number, and that is local, because being under the number bounds the shape: a connected shape
spanning `n` units needs at least one unit of area in each of those `n` columns, so its area is at
least `n`. A shape reaching the rule's own area past a region holds at least that much and keeps
the rule, so what the walk could not see cannot have changed the answer.

**Non-local rule**:
A rule with no finite reach, whose answer no halo can settle. There is none here. A rule over a
whole net, or a density over a window the caller did not give, would be one, and would need a
mechanism the walk does not have.

**Finding**:
One violation of one rule, as the thing a reader acts on: the rule it breaks and the violation's own
outline, whatever shape that is. An L-shaped gap is one finding and not one per rectangle of its
decomposition, and a violation with a hole in it does not claim the hole. A finding has no identity
that survives an edit, which is why two runs are compared by place and not by row.
_Avoid_: error, marker, violation (a finding is not yet a fault: it may be waived), DRC result

**Halo**:
How far past a region a walk reads, so that cutting the area does not change the answer. It is the
rule's own reach, because a local rule's answer at a point cannot be changed by anything further
away than that. It decides **what is read** and nothing else: it is not the spacing
rule's edge of the world, and using it for both was a bug. Its width is the rule's **reach**, which
is the rule's own distance for three of the five and the rule's own area for the other two.

**Place**:
A connected group of what overlaps what, across two runs of the same rule: the unit a run-to-run
comparison answers about. A place is unchanged, changed, fixed or new, and each side's count is part
of the answer, because a fix in the middle of a long violation splits it and the two runs need not
agree on how many violations a place holds. Overlap is by area and not by box, and not by touching -
touching would chain neighbouring findings into one place.
_Avoid_: match, pair (neither survives an edit that splits or joins a violation)

**Waiver**:
A decision that a named finding is accepted: its own geometry, the rule it is about, a tolerance,
and who decided, why and when. The geometry is what matches; the rest is what makes it reviewable.
A waiver that covered nothing is **stale**, and saying so is the point - otherwise it suppresses
nothing, for ever, and nobody knows.

**Category**:
The groups a finding's rule is filed under, outermost first, so that a rule can sit under a group
of rules; the rule is the leaf, and category then rule is the path of the **tree** a reader browses
a run by. This engine's own findings have none; a run read from another tool's results has the
category path its items name.
_Avoid_: rule group, check name (a category is not itself a rule)

**Review**:
What a reader decided about each finding of a run, kept in a file of its own beside the findings:
one line per finding, filed under a key hashed from its category, rule, cell and geometry, with a
**flag** - visited, important or waived - and a note, who decided and when. A waived line is a
waiver as it stands, so waiving while reviewing is writing the waiver.
_Avoid_: triage, annotation (an annotation is drawn on a picture)

**Results file**:
Another tool's check results as a file, read in as findings and a review and written back out.
_Avoid_: marker database, error database

**Ring**:
One closed outline of a Region, counter-clockwise for an outer boundary and clockwise for a hole,
so the signed areas of a region's rings add up to its area. A ring has no point where the boundary
runs straight.
_Avoid_: contour (a measured shape, see the roadmap), loop

**Orthogonal transform**:
A transform a Region can be put through exactly: a rotation by a multiple of 90 degrees, a mirror,
a whole-number magnification and a whole-number displacement. Anything else would take the region
off the axes or off the grid, and is refused rather than approximated - the nearest region to a
diamond is not the diamond.


**Record count**:
How many records one cell's own definition holds on a layer, with the *expanded* count being how
many that is once a repetition inside the cell is counted per copy. It is what the file stores, and
it never looks below the cell: a cell that only places others has a record count of nothing. Taken
from counts the index holds, so asking costs no read.
_Avoid_: shape count (ambiguous between this and the hierarchy total)

**Hierarchy total**:
How many shapes the hierarchy at a cell holds on a layer, counting a placed cell once per
placement and a repetition once per copy. It is what a chip has where the record count is what a
file stores, and the two differ by the whole hierarchy: in a file whose top cell places one cell
eight times, the record count is nothing and the hierarchy total is everything. Either is a
confident wrong answer to the other's question, which is why they are named apart and asked for
by separate calls.

**Ghost cell**:
A cell something places and nothing defines. It holds no geometry and no placements of its own,
and the index counts it as a cell of the file like any other, so a walk over the cells meets it and
a count of them includes it. Not an error: a layout may legitimately be one piece of a set, and
`docs/limits.md` says what each command does with one.

**Placement count**:
How many placements a cell's own definition holds, a repetition counted once per copy - so a cell
that places one other cell with a sixteen-fold repetition has a placement count of sixteen, not
one. It never looks below the cell: the placements inside what it places are that cell's own
count. The file-wide figure is this summed over every cell.
