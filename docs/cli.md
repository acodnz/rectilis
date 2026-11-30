# rectilis CLI

Every command of the `rectilis` binary, with its options, conventions and exit codes. The
[README](../README.md) has the quickstart; this is the reference.

## Usage

`cargo build --release -p rectilis-cli` builds the `rectilis` binary. It reads GDSII and OASIS (strict or
not, with or without CBLOCKs), either of them gzip-wrapped, and keeps a persisted index beside each layout, so the first
command on a big file builds the index and later ones start in seconds.

```
rectilis index <file> [--force] [--tile-all]            build the index or confirm it is fresh
rectilis info <file>                                    format, units and index state; builds nothing
rectilis stats <file> [--top NAME]                      cells, instances and per-layer counts
rectilis clip <file> --box X1,Y1,X2,Y2 -o <out>         the part of a layout inside a box
rectilis filter <file> --layers 1/0,2/0 -o <out>        a layout restricted to some layers
rectilis rewrite <file> --strict -o <out.oas>           strict-mode OASIS, streamed
rectilis apply <recipe.json>                            merge, flatten, rename, map, transform, prune, clip
rectilis render <file> --box X1,Y1,X2,Y2 --png <out>    a window of the layout as a PNG
rectilis render --view <view.json> --png <out>          what a view document shows, as a PNG
rectilis render --views <list.json> --out <dir>         one PNG for each view of a list
rectilis view <file> [--at PLACE] [--out <view.json>]   a view document: a place to send someone
rectilis view <file> --at PLACE --add <list.json>       the same place, added to a list of views
rectilis measure <file> --at X,Y [--layers 68/20]       the width or the gap at a point
rectilis diff <first> <second> [--sliver U] [-o <out>]   what two layouts do not share
rectilis check <file> --space 1/0:50nm                    what breaks a geometric rule
rectilis compare <before.jsonl> <after.jsonl>           what an edit fixed, and what it broke
rectilis results import <db.xml> --out <run.jsonl> --dbu 1nm   another tool's results as findings
rectilis results export <run.jsonl> --out <db.xml> --dbu 1nm --top TOP   findings for another tool
rectilis replay <session.jsonl> [--out <dir>]           run a recorded session again, to the byte
```

`stats` writes its report as it computes it, so memory does not grow with the number of top cells; a failure
part-way exits non-zero and may leave partial output on stdout.

No command writes over a file it reads, nor over a file that holds something else. Before it
reads anything, each command compares every file it would write - `--out`, `--png`,
`--findings`, `--groups`, `--add`, an index it builds, the lock and `.verified` file beside each
index it opens, the pictures of `--views` and the session `RECTILIS_RECORD` names - with every
file it reads: its layouts, the second layout of a view or of `--against`, their indexes, a view
document and the layouts it names, a list of views, findings, waivers and the layer map. Which
file a path names is asked of the file system by opening it, so a path that reaches a file by its
own name, through a link or a `..` past one, as a hard link, as `/dev/fd/N` or `/dev/stdout` with
that file open there, or in other letter case on a file system that ignores case, names that
file. A write that names a file the command reads is refused with `invalid_argument` (exit 1)
naming what the file is, and nothing is written, not even a lock; so are two outputs of one run
that name one file, and two that are not there yet count as one when their folder takes the two
names for one file, as a folder that ignores letter case or Unicode form does; the folder is asked
by making an empty file under one name, looking for it under the other and removing it. A
layout, a picture, findings, groups and the record of `--views` are then written at the path as
it was given, never at a spelling made from it; a view document, a list of views and a session
are written at the file the path leads to, every link followed, as the paragraph after next says.

An output writes over or adds to a file already at its path only when that file is empty or
holds what the output writes: a picture over a PNG, findings over findings, groups over groups,
a view document over a view document, a list of views over a list, a session over a session, the
record of `--views` over such a record, an index over a file that starts with the bytes every
index starts with (`RCTIDX`), and a `.verified` file over one of its 24 bytes. Findings, groups
and a session are told by their first complete line that is JSON, after a byte-order mark, blank
lines and a line cut off as it was written: one with `rule` and `piece` is findings, one with
`rule` and `change` groups, and one with `rectilis_session` a session, so a session whose first
call was cut off is still one. A layout (`--out` of `clip`, `filter`, `rewrite` and `diff`, the output of `apply`, and
`--out-inner`) is written over an empty file, and over a GDSII, OASIS or gzip file only when the
call passes `--overwrite`, or a recipe of `apply` says `overwrite`: a layout is the one output nothing in the call can make again, and a
path a script built that names one it meant to keep looks like any other. Anything else is
refused with `invalid_argument` and left as it was, so a path that names a layout the command
does not read, typed or through a link, costs nothing: remove the file or name another path. A
picture is held to this as much as a document is, since what a wrong path loses is the file that
was there, whatever is written in its place. A path no file can be written at - one ending in a
separator, a folder, or a name in a folder that is a file - is refused the same way, as is an
`--index-dir` that is a file, each naming the option that gave it. The kind of the file at the
path is asked again right before the output is renamed into place, so a file put there while the
command worked is kept too, and the finished output is removed.

Every output is written beside its path and renamed into place, so a reader that has the old file
open keeps its bytes, and a run that fails leaves the old file as it was. An output named by a
link replaces the link, and the file the link named is left as it was: a findings file, a picture
or a layout is made new at the path given, never written into a file the call was not given. A
view document, a list of views and a session named by a link are the exception: they are
documents a person keeps under one name and adds to, so the file the link names is the one
written, and it is that file that must hold a document of its kind (see `view` below). A pipe, a
device or a socket, `/dev/null` and a terminal among them, is written to as it is, since a file
renamed into its place would replace it; it is held to the first rule only, since the shell that
opened it chose it and nothing is kept in it, and a run that fails part-way may have written part
of its output there. A regular file reached through a descriptor, such as `/dev/stdout` sent to a
file or `/dev/fd/N`, is written to as it is too, since no file can be made beside it, and is held
to both rules: the shell chose it, but what `1<>layout.gds` loses is the layout all the same.
Which of these a path is is asked of what opening it gives, never of how it is spelt, so
`/dev/../x` is the file `x`.

Coordinates are database units. A layer list is `1/0,2/0`; `1` alone means every datatype of
layer 1. `--top NAME` picks a top cell when the file has several. The output format of `clip`
and `filter` follows the extension: `.oas` is strict OASIS with CBLOCKs, `.gds` is GDSII.

## Global options

- `--json`: one JSON object on stdout instead of text. An error is `{"error": "...", "code": "...", "exit_code": N}`: the message, the stable code a script compares, and the exit code. A failure that is a limit adds `limit`, an object with the limit's `name` and the value it had (`limit`), what the work needed (`need`, with `need_at_least` set when that is a floor) where the engine knows, and `suggested`, the memory budget to pass, where raising it is the remedy. Every code, exit code and limit name is in [errors.md](errors.md).
- `--quiet`: no progress or warnings on stderr.
- `--overwrite`: let a layout output replace a layout already at its path, which is otherwise
  refused (see above). No other output needs it.
- `--index <path>`: use this index file instead of the default location.
- `--index-dir <dir>`: keep the index of every layout the command reads in this directory, and
  write nothing beside a layout (a relative `<dir>` is read against the current folder, as every
  path on the command line is; `RECTILIS_INDEX_DIR` must be absolute, having no command line to be
  relative to): the index, its lock and its `.verified` file all go there. Each
  is named `<hash>-<file name>.rctidx`, the hash taken of the layout's full path, so two layouts
  never share one and a second run finds the first's. `diff` and `--against` keep both of their
  layouts' indexes there. `$RECTILIS_INDEX_DIR` (an absolute path) does the same for every
  command, the viewer and the Python and C libraries; the option wins over it, and `--index`
  cannot be given with it. See [index-file.md](index-file.md).
- `--layer-map <path>`: names for layers, one `NAME LAYER/DATATYPE` per line, `#` starting a comment and blank lines ignored. Anywhere a layer is named - `--layers`, and every rule of `check` - a name may be written instead of numbers. An OASIS file's own LAYERNAME records are read without this; GDSII holds no layer names, so a map is the only way to name one. A name in the map wins over one in the layout.
- `--threads <n>`: worker threads (default one per core). Opening a big index checks its directories on all the cores whatever this says, as hashing a source file already does.
- `--memory-budget <bytes>`: the memory an index build keeps within (default 2 GiB, floor
  64 MiB; a smaller value is a usage error). `render` also sizes what each band of its query holds by what the index says its blocks take
  and draws as many bands at once as the budget holds (a usage error, naming the budget, when it
  holds none). A layout with small blocks renders at the floor; one with polygons of millions of
  vertices needs more, about 100 bytes of heap for each vertex. The budget is for the live heap:
  what the allocator keeps after a free and the pages of files the process maps are counted
  by the operating system but not by it. A build with cargo's `--features count-heap`, which the tests and
  benchmarks use and the shipped binary does not have, reports it as `peak_heap_bytes` in
  `render --json` when `RECTILIS_COUNT_HEAP=1` is set. `clip` decodes within a share of the budget too.

  Known limit of the index's blocks. A polygon is tiled whole: a
  polygon whose raw bytes plus the 16 bytes a vertex takes decoded pass 288 MiB (about
  2.4 million vertices of the worst kind, 16 million of the best), or whose raw bytes pass 32 MiB,
  cannot be put in a block. Its cell is then left untiled and read from the source, which is
  slower and draws such a cell in the source's order and not the tiles'; for a gzip input, which
  is always tiled, `rectilis index` stops and says to un-gzip the file. A render also stops, naming
  the memory budget, when the polygons it must fill, or the instance blocks a walk down from
  its top cell holds at once, need more than the budget allows (a 16th of it for the blocks,
  up to 512 MiB).

Exit codes: 0 success, 1 usage error, 2 the input could not be read (corrupt, unsupported or
refused), 3 I/O or lock error, 4 `diff` found a difference, `check` found a broken rule, or `compare` found a violation the
later run introduced, or `replay` found a call that did not reproduce. 4 is not a failure: the run worked
and the two layouts are not the same, which is what a gate reads. `diff` also exits 2 when a
layer could not be compared at all, because its answer is then not a verdict on the whole layout.
Which exit code each failure earns is one table, shared with the Python and C surfaces, in
[errors.md](errors.md); a panic, which is the tool's own failure, exits 101.

## Commands

Index a layout. The report (`--json` for machine use) gives the index size against the source,
the number of cells and instances, and the peak memory of the build.

```
rectilis index chip.gds
```

Describe a file without indexing it. This is what to run on a 10 GB file to decide whether to
index it. It writes nothing, but it reports the index where every other command would look for
one, so a `$RECTILIS_INDEX_DIR` that is not an absolute path is refused here as it is there
(`invalid_argument`, exit 1), rather than answered as no index. An absolute one that holds no index
of the file yet gives `"index": null`, since there is nothing in it to describe.

```
rectilis info chip.oas
```

Count cells, instances and shapes per layer, for every top cell or one of them.

```
rectilis stats chip.gds --top chip_top --json
```

Everything in that report is also a library call, from 2026-11-03: `layer_counts` for what a
cell's own definition holds per layer, `layer_totals` for what its hierarchy holds, and
`cell_info` for the cell's own figures - records, placements, the depth below it and whether it is
a ghost - on the Python surface and the C ABI alike (`docs/python.md`, `docs/c-api.md`). The
file-wide placement and ghost counts are those summed over the cell walk, which is how this
command arrives at them too. A script does not have to run it and parse its report any more; what
the command gives that a script does not want is one report of the whole file in one pass, in a
form a person can read. The report's `file.properties` counts the properties the index keeps -
the file's, every cell's and every element's - and `Index.properties` reads them.

Compare two layouts. The difference on a layer is the symmetric difference of the areas the two
files cover there, reported by the area it covers in square database units; a file against itself
is empty on every layer. Exit 4 says the two differ, so a gate reads the exit code and need not
parse the report.

```
rectilis diff before.oas after.oas --json
```

The comparison is of the layouts, not of the files: both sides are queried flat, so the same
geometry written with a different hierarchy is no difference, and an edit inside a cell is found
at every placement of it.

`--layers 1/0,met1` compares those layers and leaves the rest unread, which is the question a
reviewer usually has: implants and fill change for reasons nobody is reviewing, and a whole-file
answer buries the one difference that matters. It is not a trim of the report - the layers left
out are never queried - so comparing the metals costs the metals. Names work here as they do in a
rule, from `--layer-map` or the file's own table. A list that comes to no layer, such as a bare
`99` the first file has no datatype of, is refused with `invalid_argument` (exit 1) rather than
compared: a comparison of nothing would pass two files that differ. Python, C and C++ refuse an
empty list the same way. Without `--box` the area walked is the union of the two top cells'
boxes. `--region-side` sets how finely that area is cut, which bounds the memory one comparison takes
and does not change the answer; `regions_compared` and `region_side` in the report say how many
it took and at what size. The default divides the walked area into 64 regions each way, so the
count stays bounded whatever the layout is: a length cannot suit both a fixture a thousand units
across and a die a billion across. It trades the other way, since a region of a dense die holds
more geometry the bigger the die, so a caller that knows its layout sets the side itself.
`--sliver U` drops a difference that vanishes when it is shrunk by `U` database units on every
side, which is how grid noise is told from an edit: a strip up to `2U` across goes, however long
it is and however much area it holds, and a shape wider than that in both directions comes back
exactly as it was. The rule is not local to a region - whether a piece is thin depends on what
lies beside it - so each region is compared over a window `2U` wider and the answer cut back
afterwards, and the sliver setting, like the region side, does not change the answer.

Two cells that fingerprint alike hold the same content to the bottom of the hierarchy, so the
comparison answers at once without querying anything: `skipped_identical` is true and
`regions_compared` is 0. That is the run a gate meets most, the one where nothing changed, and it
turns a read of both layouts into a read of two numbers. It cannot change an answer, only the
work, because a fingerprint is equal only for content that is the same; `--no-skip-identical`
compares region by region anyway, which is how that is checked. It also answers where the geometry
cannot: two identical files need nothing compared, so a layer the boolean engine would refuse
never has to be.

Two revisions of one layout are not identical, and most of a die is still shared between them. So
before any geometry is read both hierarchies are read, and every placement whose cell has the same
fingerprint in the same place is cancelled against its twin on the other side; what is left is the
only geometry the two files do not share, and only the regions it reaches are compared.
`regions_skipped` in the report says how many regions that saved, and the pair of counts together
are the regions the area came to. The work a comparison does then follows what changed rather than
how big the layout is, which is the whole point of reading a hierarchy at all.

How much it saves depends on what the revision did, and measured on two consecutive revisions of a
hardened block it saved nothing: re-placing and re-routing moves every cell, so no placement
cancels its twin and every region is compared. It pays where a revision leaves part of the
hierarchy where it was - a chip assembly whose blocks mostly did not move - and where it cannot it
costs a few per cent of the time and some memory for the attempt, which `--no-skip-shared` turns
off. Like the skip above it cannot change an answer - outside those boxes both sides are a union of the same pieces in the
same places - and `--no-skip-shared` compares every region anyway, which is how that is checked. It
reaches a verdict the geometry cannot in the same way: a region the two files share needs no
comparison, so a shape in it that the boolean engine would refuse does not make the answer
incomplete.

`--first-map` reads the first layout through a layer map that renumbers, drops and copies, the
`layers` JSON of a recipe ([recipe.md](recipe.md)) in a file or given as it is when it starts with
`{`. A layout written through a map is then compared with its original read through the same map,
and that comparison is empty; it is also how layer A of one file is compared with layer B of the
other. `--layers` names layers as they are after the map. Both skips above are off when a map
changes anything, since a fingerprint is of a file's own layers.

```
rectilis diff chip.gds chip-168.gds --first-map '{"map": {"68/20": "168/20"}}'
```

`--out` also writes the difference geometry, as OASIS or GDSII by the extension, in the
coordinates of the two top cells, so it lines up with either of them when both are open. It is
written region by region as the walk finds them, so a die's difference is never held in memory,
and the file is written even when there is no difference, holding one empty cell.

`--findings PATH` writes the difference as findings, in the JSON Lines `check --findings` writes:
one line per connected piece per layer per side, with the rule `diff LAYER/DATATYPE`, the piece's
rings (the outline, then any holes; a piece that pinches to a corner has one outline, through the
corner) and `side`: `first` for a piece only the first file covers, which the second removed, and
`second` for one only the second covers, which it added. Where the two touch, as when a shape
moved by its own width, they are two pieces, one of each side; before 2026-11-25 they were one
piece with no `side`, and a reader that does not know the field reads the file as it did, with
those pieces counted apart. The viewer's findings panel, `render --annotate` and `compare` read
it as they read a check's, so a reviewer walks the changes one by one and two revisions of a
change can be compared like two runs of a rule. It is bounded the way a check's findings are: the
walk holds only the pieces that reach a cut between regions, merging them once the area is walked,
so a piece is whole whatever `--region-side` is, and every piece is written. The report's `pieces`
is how many; when `complete` is false they are of what could be compared, not of the whole. It
takes the rectilinear engine only, since an octilinear piece can have a corner on a half unit, so
with `--octilinear` it is refused before either file is read. A file against itself writes an
empty file.

`--octilinear` compares with the other boolean engine, which takes an edge at forty-five degrees
exactly instead of refusing it. The area it reports is then in eighths of a square database unit,
under `area_eighths` rather than `area`, and `octilinear` in the report says which engine ran. The
unit is not a loss of exactness but the price of it: an octilinear area need not be a whole number
of square units. A triangle one unit on a side covers half of one, and a difference walked in
regions gives pieces that are not whole numbers even when the whole is - a diamond of 200 square
units cut into regions of thirteen has fourteen pieces that whole units could not state. The field
is renamed rather than reused, so that a reader of an octilinear report who goes looking for `area`
finds nothing instead of a number eight times what it expected.

What it does **not** do is help with `rounded`. A placement turned by other than a right angle has
its geometry rounded onto the grid by the query, before either engine sees a polygon - which is the
fault that once reported a diamond of 200 square units as 196 - so choosing this engine changes
nothing about that and `complete` stays false. The two look alike and are not: one is a shape the
engine refuses, the other a shape that reached the engine already rounded.

`bbox` stays in whole database units with the flag, which is worth saying because everything else
octilinear is in halves. It is the difference's own box rounded *outward*, which keeps it a box the
difference fits in; rounding inward would not.

`--sliver` works with it, and keeps its meaning: what is more than `2U` across in both axes
survives. That is not the same as "comes back unchanged", and the difference is in the geometry
rather than the rule. A rectangle wider than the rule is returned exactly as it was, because
shrinking and growing a box are inverse. **A diamond loses its tips**, because they really are
thinner than the rule, and removing what is thin is what the rule is for.

`--out` works with it, and **rounds**. An octilinear difference can have a corner on a half
database unit - where two diagonals of opposite slope cross - and no file holds a coordinate
between two units, so `--out` writes the difference rounded **outward**: a superset, which misses
nothing. `--out-inner` writes the matching inward rounding, a subset, so the two files bracket the
exact difference between them; it needs both `--out` and `--octilinear`, there being nothing to
bracket when the geometry is already on whole units. One walk writes both, so the promise that a
die's difference is never held in memory is kept.

`out_rounded` in the report says whether any vertex actually had to move. It is false for a
rectilinear difference and false for most octilinear ones, since a half unit needs two diagonals of
*opposite* slope to cross: a difference made by moving a chamfered edge has none, and nor has one
from an even displacement. Where it is true, the exact area is still the `area_eighths` in the
report - the file cannot hold it, which is the whole reason the report says this - and the band
between the two files is at the **ends** of the geometry rather than along it: a sloped edge is
written exactly where it was, and each vertical cut and each rounded apex is within one database
unit. So the band is a large share of a small difference and a negligible one of a large: 43% of a
difference two units across, 0.8% of one a hundred units across.

`out_rounded` is not the report's `rounded`, which lists the cells whose placement the engine could
not put on the grid exactly. That one is about the comparison; this one is about the file.

What is written stays octilinear, which is not a detail: the rounding moves each edge's supporting
*line* rather than its two ends separately, so every slope survives and `rectilis diff --octilinear`
reads the written file back. A rounding that moved the ends independently would bend a forty-five
degree edge to some other angle, and a file this tool cannot compare is a file it cannot check its
own work against. Halving the output file's own database unit would have been exact and was
rejected for the same reason among others: a reader honours a foreign unit and then resnaps the
geometry into the unit its own database already has.

Two files whose database units are of different physical size are refused rather than compared,
because their coordinates would agree while the layouts do not. Without `--octilinear` a shape that
is not rectilinear cannot be compared, because the engine that is used by default takes rectilinear
geometry only.

A placement turned by anything but a right angle is reported in `rounded` and makes `complete`
false. A quarter turn, a mirror, a whole magnification and a whole translation all move a database
unit onto a database unit; forty-five degrees multiplies every coordinate by the square root of
two, so the geometry under such a placement cannot be read exactly and is rounded to the nearest
unit. The comparison still reports an area - a reader who wants it can have it - but it is wrong by
up to a unit on each coordinate where those cells reach, which is why it is not called complete.
The entry names the cell and the box it covers. This is not the boolean engine refusing a diagonal
edge: a shape whose own edges are diagonal comes out of such a placement axis-aligned, so there is
nothing left to refuse and the number would otherwise look exact.

That refusal is per layer and does not end the run. The report carries both what was found and
what could not be judged: `refused` names each layer with the file it is in and the box to look
in, and `complete` is false. The exit code is then 2 rather than 4 or 0, because the comparison
was not of the whole layout - a gate must not read a clean pass from a run that skipped a layer.
`--skip-unsupported` says the caller knows: the refusals are still reported and the exit code
becomes the verdict on the layers that were compared.

Check a layout against geometric rules. There are six kinds, each written as a flag that can
be repeated, and a check needs at least one:

| | | |
|---|---|---|
| `--space 1/0:50nm` | layer 1, datatype 0 must keep 50 nanometres of clearance from itself | where no 50 by 50 box fits in a gap |
| `--width 1/0:60nm` | its shapes must be 60 nanometres across | where no 60 by 60 box fits in the shape |
| `--enclosure 1/0:2/0:30nm` | layer 1/0 must be 30 nanometres inside layer 2/0 | where it is not covered with that to spare |
| `--area 1/0:1000dbu2` | its shapes must hold 1,000 square units | the shapes that hold less |
| `--enclosed-area 1/0:4000dbu2` | the **holes** in it must hold 4,000 square units | the holes that hold less |
| `--perimeter 1/0:200dbu` | its shapes must have 200 units of boundary | the shapes whose boundary is shorter |

`--space 1:50nm`, `--width 1:60nm`, `--area 1:1000dbu2`, `--enclosed-area 1:4000dbu2` and `--perimeter 1:200dbu`
apply the rule to
every datatype of layer 1,
each checked and reported on its own, because a layer's datatypes are different drawings. An
enclosure rule names both datatypes: it is about a pair of layers, and expanding a bare one would
multiply out into rules the caller never wrote. Exit 4 says a rule is broken, so a gate reads the
exit code and need not parse the report.

### A layer may be named instead of numbered

`--space met1:50nm` works where the name is one the file carries, or one `--layer-map` gives. A
deck is written against names and a layout file is numbers, so somebody checking a real file keeps
that translation by hand and gets it wrong eventually.

Where the names come from, in order: `--layer-map` first, because the caller gave it for this run,
then the layout's own names. An OASIS file may carry LAYERNAME records (19) and this reads them;
GDSII carries no names at all, which is what the map file is for.

A name is told from a number by its first character, so a layer *called* `12` cannot be named
here. That is the right way round: a file naming one layer after another layer's number is a file
whose names cannot be trusted, and the numbers always work.

Three refusals, each closing a path that would otherwise report clean on geometry it never looked
at. A name neither the map nor the file knows is refused, and the message lists the names the file
does carry - a mistyped name that matched nothing would check nothing and pass. A name that stands
for **text** in the file is refused: a LAYERNAME record says whether its ranges are a layer and
datatype or a textlayer and texttype, and a rule is about geometry. And a name covering several
layers cannot be an enclosure rule's layer, which needs exactly one each; that refusal comes when
the file is open, because until then there is no way to know how many a name stands for.

A name covering a range is otherwise one rule per layer in it that the file uses, the same as
naming a bare layer number.

### The unit is written every time

A rule's number says what it is: `50dbu` is fifty database units, `50nm` and `0.05um` are a
physical length the file's own grid turns into database units. A bare `50` is refused.

This is the one place a check cannot afford to be quiet. A deck is written in microns and a
layout file is not, so `--space 1/0:50` typed by somebody who meant fifty microns is fifty
database units: a rule a thousand times smaller than the one they wrote, which passes everything
and reports clean. Reading the unit off the number's shape - a whole number meaning database
units, a decimal meaning microns - is the same trap wearing a disguise, because a value that
gains or loses a decimal point on its way to the command line changes unit and nothing says so.

Area rules take an area, in `dbu2`, `nm2` or `um2`. A length in an area rule is refused rather
than squared for you, since squaring it would answer a rule you did not write.

A physical length is refused, not rounded, when it is not a whole number of this file's database
units. Rounding it would check a rule nobody wrote, and the report would then name a length the
file cannot hold. The message says how large one database unit of the file is, which is what you
need to pick a number it can express.

The report carries both: `rule` is the rule that was checked, in this file's database units, and
`written` is the text that produced it. On a grid of half a nanometre, `--space 1/0:50nm` reports
`rule` as `space 1/0:100` and `written` as `1/0:50nm`.


```
rectilis check chip.oas --space 1/0:50nm --space 2/0:70nm --findings drc.jsonl --json
rectilis check chip.oas --width 1/0:60nm --enclosure 1/0:2/0:30nm
rectilis check chip.oas --area 1/0:1000dbu2 --json
rectilis check chip.oas --space 1/0:50nm --waivers waived.jsonl
```

Every rule is an exact operation on the geometry, and every one of them has a **reach** beyond
which nothing can change its answer, which is what lets them all be walked region by region: each
region is read with a halo of the reach. Three rules reach their own distance, the two area rules
their own area, and a perimeter rule half its own number. The report's
`rules` list carries each rule's `kind`, its layers, its `units`, its `reach` and the
`region_side` it was walked with, beside the counts, so a reader need not take a rule's name apart
to get at them. The reach beside the side is what says whether the cutting was worth it: a region
narrower than the reach is nearly all halo.

An area rule reaches much further than the other three, and the reason is worth a paragraph
because it decides how to call it. An area is a property of a *whole* shape and abutting shapes
are one shape, so no bounded neighbourhood can tell you a shape's area. But the rule does not ask
for the area; it asks whether the area is **under** a number, and that question is local, because
being under the number bounds the shape: a connected shape spanning `n` units needs at least one
unit of area in each of those `n` columns, so its area is at least `n`. A shape reaching the rule's
own area past a region therefore holds at least that much and keeps the rule. So the reach of
`--area 1/0:140000dbu2` is 140,000 database units, and `--box` needs no special case: a shape that
leaves the box carries on outside it, and if it carries on that far it keeps the rule.

The practical consequence is that `--region-side` matters for an area rule in a way it never does
for the other three. A region of side `s` is read as `(s + 2 × reach)` squared, so a region
narrower than the reach is nearly all halo. Left to itself the check chooses a side of at least
twice the reach for exactly that reason, and the `region_side` in each rule's row says which it
used. Measured on a 2.8 by 1.76 mm block with 985,000 shapes on the layer and a rule of 140,000
square units: **6 s** at twice the reach, **11 s** at a side of 1,000,000, and **151 s** at the
side a plain 64-by-64 division would have chosen - the same 537 findings every time.

An area rule is measured on the **merged** layer, so two abutting rectangles are one shape and the
rule is about what they make together. A hole does not count towards the area, for the same reason
it is not metal.

How large a hole may be is that different question, and `--enclosed-area` is it. A **hole** is a
void the merged layer encloses - formally, a bounded connected component of the layer's complement,
which is the definition that settles the awkward cases without a special case for any of them. An
island sitting inside a hole is layer and not void, so it does not count towards the hole's area;
a notch that opens to the outside is part of the unbounded component and so is not a hole; and the
room around a shape is that same unbounded component, however small the shape is. Its reach is its
own area too, by the same lemma applied to the complement: a void spanning `n` units holds at least
`n` square units. The two rules are separate because they are separate questions, and a real deck
gives them different numbers - the metal and its holes are not held to the same floor.

`--perimeter` asks a third question about the same shapes, and it is deliberately not a foundry
rule. The public library-exchange format carries a minimum area and a minimum enclosed area and
has no keyword for a minimum perimeter, because a boundary is something a rule deck measures on a
layer rather than something a place-and-route tool is told to honour. It is here as the operation
the decks perform, in the same under form as the rest: `--perimeter 1/0:200dbu` reports the shapes
whose boundary is shorter than 200 database units, holes counted, since a hole's ring is boundary
as much as the outline is.

It is not the area rule in other units, and the difference decides which to reach for. An area
ranks a shape by its extent times its width; a boundary ranks it by extent, because a 1-wide
shape's boundary is about twice its length. So a 1 by 100 sliver holds 100 square units and has
202 of boundary: `--area 1/0:200dbu2` reports it and `--perimeter 1/0:200dbu` clears it. The perimeter
rule catches a short stub however wide it is, and the area rule catches a sliver however long. A
hole is the other place they disagree about the same shape - it takes away area and adds boundary.

Its reach is **half** its own number, which no other rule's is. A connected shape's boundary is at
least twice its box's width plus height, because the boundary crosses every vertical line of the
shape's span twice, so a shape spanning half the rule's number already has all of it and keeps the
rule. That halves the halo an area rule of the same figure would need. The maximum direction is
not offered, and the reason is the same lemma read the other way: a shape spanning the reach would
be known to break a maximum rule without the walk holding the shape that proves it, so it could
neither report its geometry nor tell one region's sighting from the next one's.

One violation is one finding, whatever shape it is: an L-shaped gap is one finding and not one per
rectangle of it, a violation with a hole in it does not claim the hole, and two parts meeting at a
single corner are one finding whose outline runs through the corner. The text output is one
line per finding with the box it fits in and the area it covers; `--findings PATH` writes them as
JSON Lines, one object per line carrying the rule's name and the piece's rings in database units,
which is the form the tools around this read. `--json` gives the run's report instead: the rules,
a count each, and whether the layout came out clean.

Without `--box` the area checked is the top cell's own box. `--region-side` sets how finely that
area is cut, which bounds the memory one check takes and does not change the answer: each region
is read with a halo as wide as the rule, so a violation is never invented at a cut, and a
violation that crosses a cut is held and fused with what the next regions see, so it is reported
once and carries the whole of itself even where it is longer than a region. `fused` in the report
says how many findings came out of that, and a `fused` of 0 says the cutting touched nothing.
Every finding stops at the edge of `--box`, whatever the rule: past it the check has not read
everything a rule turns on, so what it said there would change with `--region-side`. A shape too
small for an area rule that crosses the edge is reported as its part inside.

With `--area` the side is the one knob worth setting by hand, for the reason given above: the
reach is the rule's own area, so a region under twice that is mostly halo. The default already
holds to twice the reach, and a larger side is often faster still.

`--waivers PATH` applies a decision that some violations may stand. The file is JSON Lines, one
object per line, carrying the same `piece` a finding carries, so **a findings file is a waiver file
with a reason added** - which is the whole workflow, and the one thing this field complains that
waivers do not have. A piece is read as the area an odd number of its rings go round, so its rings
may come in any order and either way round, and a hole needs no marking: **a ring inside another
is a hole**, whichever of the two is listed first, and a box drawn round a smaller one waives the
space between them and not the smaller box. Rings that share no area are separate parts. Two rings
that overlap without one holding the other, or the same ring twice, are refused (exit 1) with the
line and the two rings named, because read that way their overlap would not be waived and the
waiver would come back stale with nothing to say why; draw such an area as one ring. Beside the
piece a waiver may carry `rule` (left out, it waives any rule),
`tolerance` in database units, and `decider`, `reason` and `date`, which the report hands back
with it. A line that names a `category` or a `cell`, and every line of a review, waives only
a violation filed under that category in that cell - none named is no category and the top cell -
so the same rule name under another category or in another cell is not waived; a line naming
neither waives its rule wherever it is filed. The report gives each waiver's `scope`, null for
one of the second kind and its `category` and `cell` (null for the top) for one of the first, and
a stale waiver's line says where it was held. A waiver covers a violation only when the **whole** of the violation lies inside the
waiver's geometry grown by the tolerance: half a violation is still a violation, and a waiver that
hid the other half would be the one thing a waiver must never do.

A waived violation is not a finding: it is counted in `waived`, left out of `--findings`, and does
not change the exit code. And a waiver that covered nothing is reported as **stale**, with its
reason and its date, in `stale_waivers` and on a line of its own. That is the half of waiving
nobody provides: without it a waiver whose geometry has gone keeps suppressing nothing, for ever,
invisibly, and an integrator meets the error again as if it were new.

What this rule means where two corners face each other diagonally is worth stating, because the
conventions in this field differ: the rule is that no square of the clearance fits in the gap, so
a gap that is open on the diagonal is not reported however close the two corners come, while the
channel between two facing edges is. That is the projection convention rather than the euclidean
one, which would catch the corner as well. A layer that holds a shape the boolean engine refuses -
anything not rectilinear - exits 2 rather than reporting a clean layer.

Compare two runs of the checks. The two files are findings files, as `check --findings` wrote
them, and no layout is needed: the comparison reads what the runs reported, so it is as quick as
the files are long and can be run over stored artefacts long after the layouts have gone. Exit 4
says the later run introduced a violation.

```
rectilis compare before.jsonl after.jsonl --json
rectilis compare before.jsonl after.jsonl --groups places.jsonl --all
```

The answer is per **place** in the layout, not per row of the two files, because a row join needs
an identity for a violation and this field has none: a checker numbers its findings per run, and
the numbers move when anything moves. Two findings are the same place when they are of the same
rule and their geometry overlaps - by area, so two violations sharing only an edge stay two
places - and the places are therefore the connected groups of what overlaps what. A violation an
edit split in two is one place with one finding before and two after; two that an edit joined are
one place the other way round. A place is one of four things:

| | |
|---|---|
| `new` | broken in the later run only: what the edit introduced, and the only one that exits 4 |
| `fixed` | broken in the earlier run only |
| `changed` | broken in both, and the geometry differs: worked on and still broken |
| `unchanged` | broken in both, and the geometry is identical |

`changed` is the one a row join cannot produce at all, and the reason the comparison is
geometric. It does not break the gate: the edit did not introduce that violation. The report
carries each side's area so that a place which grew is visible, and `--groups PATH` writes one
JSON Lines object per place with its category, rule and cell, what became of it, and each run's
count, area and box there. The report's `by_rule` counts the places per category, rule and cell,
since the same rule name under two categories or in two cells is two rules. Text output names the new places only; `--all` names all four kinds.

`--tolerance UNITS` is how far a violation may have moved between the runs and still count as the
same place, for a layout whose cells were shifted. It is spent once, not once on each side, so
the number means what it says. And it decides what *matches*, never what counts as unchanged: a
place matched only because of the tolerance is `changed`, because the geometry is not the same.
Without it a violation that no longer touches where it was is one `fixed` and one `new`, which is
the honest answer - the comparison knows the two runs' geometry and nothing about what the editor
did between them.

Two runs of `diff --findings` compare as two runs of the checks do, with each piece's `side` part
of its rule when both files carry it: a piece only the first layout covered in one run and only
the second in the other is one `fixed` and one `new` place, named `diff 122/16, only in the
first` and `..., only in the second`, because what one run says the edit removed the other says it
added. A file written before pieces had a `side` is compared with either kind by rule and geometry
alone, as it was before. A `side` other than `first` or `second` is a line that is not a finding.

A findings file with a line that is not a finding is a usage error naming the file and the line,
because these files are edited by hand.

The comparison is a library call as well - `rectilis.compare` in Python, `rectilis_findings_compare`
in C, `Findings::compare` in C++ - taking two runs held in memory rather than two files. What the
command gives that a script does not want is the pair read from **stored artefacts**: two files
and no layout, as quick as the files are long, answerable long after the layouts have gone. A
script that has just run both checks itself wants the call.

Read another tool's check results, and write findings for one. The format is the open
report-database XML: a tree of categories, the cells, and one item per violation with its
category path, its cell and its geometry in micrometres. The ASCII results format the commercial
sign-off checkers write is not read, because no public description of it could be cited
(`PROVENANCE.md`).

```
rectilis results import drc.xml --out run.jsonl --dbu 1nm --json
rectilis compare run.jsonl run.jsonl --json
rectilis results export run.jsonl --out back.xml --dbu 1nm --top caravel
```

`import` writes one finding per item to `--out`, as `check --findings` writes them, with the
fields a run of another tool carries: the last name of an item's category path is its `rule`,
the names above it its `category` (`["metal1"]` above `m1.2`), a `cell` when the item is not in
the top cell, and the database's generator as its `source`. `--dbu` is the size of one database
unit of the layout, `1nm` or `0.001um`, since the database is in micrometres and a finding in
database units; a coordinate is read exactly from its decimal digits, and one off that grid is
refused rather than rounded, by any tolerance. A box or a polygon is
its rings, except a polygon with an edge at an angle: every use of a finding - `compare`, a waiver,
the viewer, `render --annotate` - reads its piece as rectilinear, so such a polygon is the box its
points span, which holds the whole violation, and the report counts them as `boxed`. An edge, a path, a label, or a value of a kind the format's description names without
spelling, is the box its points span (a path's grown by half its width), with a side of no width
given one database unit so that it can be compared and waived; an item with several geometric
values is their union. An item with no geometry, such as a message, is left out and counted. The
report gives every category with the findings filed at exactly it and the items left out there,
so the counts can be held against the database's own, and text output prints the tree.

Beside the findings, `import` writes the review the database carried, `run.review.jsonl` for
`run.jsonl`: one line per item the database tagged `waived` or `important` or marked visited,
with its `key`, `flag`, the finding's rule and piece, and the item's comment as its `note`. The
viewer adds to the same file. A waived line is a waiver as it stands - `check --waivers
run.review.jsonl` reads its waived lines, with the note as the reason, and passes over the
others - so waiving in the viewer and writing a waiver are the same act. A review already there
is kept, never written over: each line's key is a hash of the finding's category, rule, cell and
geometry, so a review of an earlier run of the same checks still names every finding the rerun
reports again, and one fixed since names nothing. The database's own flags are added for the
findings the review does not already hold, and the report gives how many reviews were kept
(`review_kept`), how many of them are findings of this run (`review_matching`) and how many lines
were added (`reviews_added`). A review that does not read stops the import before anything is
written; a last line cut off as it was written is passed over and counted (`review_cut_off`).

`export` writes a findings file, and the review beside it when there is one, as a report
database: a finding with no cell in the cell `--top` names, a flag as the item's tag and visited
mark, a note as its comment. `--description` is the database's description (the findings file's
name by default). Who decided and when has no place in the format and is left out. Export then
import gives the same findings and review whenever each piece is one outline with its holes,
which is every piece a check writes; import then export keeps the tree, the counts, the cells and
the review, and drops what a finding does not hold - message texts, images, cell variants and a
multiplicity.

A results file is read as untrusted input: over 1 GiB, a hundred million XML nodes, ten million
items, 64 levels of categories or a million points in one value is refused with
`input_over_limit` (exit 2) naming the limit, and a document type declaration is refused, so no
entity can grow the file past what was measured. A file that is not a report database - its root
in a namespace among them - or a value that does not read, a box or a polygon with a second point
list among them, is `invalid_input` naming the line. A comment inside a value is passed over.

Clip to a box. Instances that lie wholly inside the box stay references (an array inside the
box stays one array); instances that cross the edge are flattened and cut exactly at the box.
A zero-area box is a usage error. A box outside the layout gives a valid, empty file.

```
rectilis clip chip.gds --box 0,0,100000,100000 --layers 1/0,2/0 -o corner.oas
```

Keep some layers and the whole hierarchy.

```
rectilis filter chip.gds --layers 68/20,68/44 -o metal.gds
```

Rewrite as strict-mode OASIS, which gives other tools (and `rectilis`) random access to cells. The
input is streamed, so memory stays at one element plus one CBLOCK however large the file is, except for the names of an OASIS input
(cell, text and property names), which are kept so that references resolve. They are held within
a quarter of `--memory-budget` (at least 16 MiB), the writer's own copy included, and `rewrite`
stops with an error past that. A GDSII input keeps no names. A cell's properties are written as
they are read.
`--no-cblock` turns compression off. Without `--strict` the command is a usage error.
`--bounding-boxes` gives every cell an `S_BOUNDING_BOX` from the input's index, building one first
if there is none. That is what lets a later open show outlines from the name tables alone, before
any cell is decoded, so it is worth the rewrite on a file that will be opened often.

```
rectilis rewrite --strict flat.oas -o strict.oas
```

Run a recipe: read one or more layouts, apply a list of operations to what they make together and
write one layout. The recipe is a JSON file, and [recipe.md](recipe.md) describes every field; the
same document is what `rectilis.apply` takes in Python and `rectilis_apply` in C, so a run made
from a script is the run made here. Its paths are taken from the recipe's own folder.

```
rectilis apply release.json --json
```

```json
{
  "inputs": [{ "path": "chip.gds" }, { "path": "cells/inv.gds" }],
  "ops": [
    { "op": "rename_cells", "prefix": "A_" },
    { "op": "map_layers", "map": { "68/20": "168/20" } }
  ],
  "output": { "path": "release.oas" }
}
```

The operations are `flatten` (to a depth), `rename_cells` (by a map, a prefix or a suffix),
`map_layers` (renumber, drop or copy layers), `transform` (a right-angle rotation, a mirror, a
whole-number scale and a move, the hierarchy kept), `prune` (cells and their placements left out)
and `clip` (what lies inside boxes). Each input can be read through a layer map and have a prefix
put in front of its cell names. When two inputs define one name, the same content - every
element with its properties, the cell's properties and the names of the cells it places - is one
cell and the later input's copy is not written; different content is kept
under a new name, `NAME_N` for input `N`, and the report lists both kinds under `merged` and
`renamed`, so merging a layout with the libraries it was built from duplicates nothing. Inputs in
different units meet at the finest, each one's coordinates multiplied by a whole number, and a
unit they are not whole numbers of is refused. The output holds the cells its top cells place:
a cell flattened into every parent, or placed only by a pruned one, is not written. The output
may be no input and no input's index (`invalid_argument`), and a layout already at its path is
replaced only when the recipe's `output.overwrite` or `--overwrite` says so. `--index` names the
index of a recipe's one input; with several, `--index-dir` keeps them all. The report gives what
was written - `cells`, `shapes`, `texts`, `instances`, the output's `format` and `dbu` in
micrometres - each input with the `scale` its coordinates took, `merged`, `renamed`, and the
properties `dropped`.

`filter` is a recipe of one input read through a map that keeps the layers asked for, and runs
on the same code.

Draw a window as a PNG. A zoomed-out render of a dense layout stays fast because what is smaller
than a few pixels is summarised and never read, and the work follows the pixels, not the shapes:
shapes under a pixel, cells under two pixels, groups of up to 64 placements (an R-tree node) under
eight pixels, cells up to 32 pixels across from a small raster of the cell (built at about one
raster cell to two pixels of the placement, 4 to 32 to a side, so a cell inside it is summarised
as a box when it is under about four pixels across) that every placement of it drawn at that size
shares, and tiles of geometry from a coarse coverage grid (cells of two pixels or less) or a
fine one (64 x 64 for each layer of a dense tile, so a tile up to about 128 pixels across). A
polygon a pixel or two across is added to the coverage buffer by its area rather than filled.
Summaries are added into a per-pixel coverage buffer per colour and composited once, on as many
threads as `--threads` allows. Polygons are painted in the order they arrive at 60 % alpha: an
axis-parallel rectangle of up to 600 pixels (however many vertices it is written with) is
blended straight into the picture by each pixel's exact share, and anything else is filled by an
anti-aliased rasteriser. `--json` reports how much was summarised under `lod` and how many
polygons were rasterised, blended or added by area (`shapes_rasterised`, `shapes_blended`,
`shapes_accumulated`). A picture of more than 100,000 pixels is drawn in bands of 128 rows, one
query each, so `shapes`, `instances_from_cell_raster`, `tiles_read` and `cell_rasters_built` count
an item that crosses the edge of two bands once in each; the picture does not depend on the number
of threads. A tile part with more than 1,024 layers has no coarse coverage grid and one with more
than 256 no fine one, and a cell with more than 256 layers has no raster: each is drawn from its
shapes instead, which costs what it cost before the grids (a read of the tile, or of the cell for
every placement) but keeps the memory of a render and of a build bounded however many layers a
file has. On one thread (`--threads 1`) the heaviest pictures take longer than the two seconds
they stay under with the default of a worker per core (at most 8): measured on a 10-core machine, a
433 MB flat file at 2048 to 4096 pixels across its central window took 3.3 to 5.4 s, the 4096
pixel whole die of the Caravel user project 2.9 to 3.1 s, and the central window of a 40 M
instance hierarchical file at 4096 pixels 7.4 s. Layers use a fixed 16-colour palette; there is no
text drawing. `--width`, `--height` and `--background rrggbb` are optional. `--exact` turns the
summaries off and draws every shape in the box as itself, whatever the picture's size, so that
`shapes` is every shape in the box once (in a picture of one band, 100,000 pixels or fewer); it is
slow on a large layout and is meant for checking a count.

`render --view` draws what a view document of version 2 adds as well (see
[view.md](view.md)): the cells it hides are left out, with everything below them and any summary
that would stand for them; the placement it looks into is drawn in full colour over the rest of
the top, which is drawn first and dimmed 70 % of the way towards the background; and its grid is
drawn over the layout in grey when its lines are 8 pixels apart or more. `--json` reports them
under `view`: `context` names the cells on the way down and counts `shapes_dimmed`,
`hidden_cells` lists the cells hidden, and `grid` says whether it was drawn and how many lines.
A hidden cell the file does not hold, or a placement its cell does not make, is refused.

```
rectilis render chip.gds --box 0,0,200000,200000 --png window.png --width 2048
```

`--view v.json` draws what a view document ([docs/view.md](view.md)) shows, in place of
`--box`, `--layers`, `--top` and `--height` (the box keeps its own aspect): its box, its cell, and every layer but the ones it hides,
each in the look the view gives it - its layer properties file's fill colour, stipple and
outline, under the colours and visibility the view lists - as the viewer draws it. The
layout is the one the view names, read against the document's folder, unless a file is given as
well. A document this build cannot read is refused as input (`invalid_input`, exit 2), and a list
of views given here is said to be one. A file whose content is not the one the view was taken of is
refused (exit 1), naming both
hashes, so a picture never shows a revision the view was not of. A view opened to a depth is
refused too, since this command draws every level and has no depth option yet. A layer
properties file that no longer holds the bytes the view names is refused the same way. What the
picture cannot show of the view - its rulers - is listed under `view.not_drawn` in the `--json`
report rather than dropped without a word. An outline is drawn over every fill, at full strength,
its width across and centred on each edge of a polygon drawn as a polygon and run on by half its
width past each end, so edges meet at square corners, slanted ones too; a polygon under four
pixels across on its longer side gets none (under that an outline is most of the shape, and an
array of such copies a sheet of outline colour), and neither do summaries of many shapes. A line style draws
the pixels its pattern sets, step by step along the edge from the picture's top left, as a
stipple is laid. An outline reaching into the picture from a shape just outside it is drawn too.
The rules are the core's (`rectilis_index::style`), which the viewer draws by as well. The legend's
`colour` is each layer's fill as drawn.

`--lyp FILE` draws from a layer properties file, with `--box` or with `--view`: each layer it names
in its fill colour, stipple and outline, and the layers it hides left out (a layer `--layers` names
is drawn whatever the file says). With `--view` or `--views` it is drawn from in place of the
layer file a view names, or over the defaults of a view that names none, and the colours and
visibility the view lists apply over it, as the viewer draws a view opened with `--lyp` or one
opened while a file is loaded. A file that cannot be read is `io`, and one that is not a layer
properties file `invalid_input`.

```
rectilis render --view here.json --lyp sky130.lyp --png here.png
```

`--views LIST --out DIR` draws every view of a list of views ([docs/view.md](view.md)), each as
`--view` draws one, into the folder `DIR` (made when it is missing), one PNG a view named by its
place in the list and its name: `01-via-stack.png`, the number padded so the files sort in the
list's order. Every view is read before the first is drawn, so a list with a view this command
cannot draw (one opened to a depth) is refused whole; one refused as it is drawn, such as a view
of other bytes, stops the run there with its number and name in the message, and the pictures
before it stay written. `--width`, `--background`, `--annotate` and `--lyp` apply to each picture. `--index`
is refused, since it names the index of one layout and a list may name several; `--index-dir` keeps
them all. The `--json` report lists under `pictures` each picture's own report, as `--view` would
give it, with its `entry` number and `name`.

After a run that draws every view, the pictures in `DIR` are the list's, so a list drawn again
after an entry was taken out leaves no picture of that entry behind.
`DIR/.rectilis-pictures.json` records each picture a run writes, with the content hash of the bytes
it wrote, and once the next run has drawn its last view it removes the recorded pictures it did not
draw itself. Only a file the record names, by a name this command gives its pictures (lower case,
in the folder itself), and that still holds those bytes is removed: a file of your own beside the
pictures, a picture you have edited since, and anything in a folder with no record are left alone.
The rule is the record rather than the names, because a name such as `02-pad.png` is one a person
could have chosen too, and a run that guessed by names would delete their file. A run that stops
at a view removes nothing: the pictures of the layout as it was may be the only ones there are, so
they stay until a run has drawn the whole list, and the record goes on naming them. The folder is one list's: a second list drawn into the same `DIR` removes the
pictures of the first, so give each list its own. A picture is written over when this run draws one
of the same name, as `--png` writes over its path. The report lists under `removed` the pictures it
took out, which does not count one it drew again.

```
rectilis render --views review.views.json --out review --width 1024
```

`--annotate FINDINGS.jsonl` draws the findings of a `check --findings` file over the picture, with
`--box` or with `--view`: every ring of each piece, holes too, outlined one pixel wide in pure red
on the pixels just inside it, and a piece under four pixels across boxed at nine pixels as well,
so a violation the picture is too coarse to show is still there to find. The `--json` report
gains `annotated`, with how many `findings` the file held, how many were `drawn` and how many lay
`outside` the window and drew nothing. One file, not several: every finding is the same colour,
so several files would draw what one file of them all does. A line that is not a finding is
refused before anything is drawn, naming its line, and without the option the picture is the
same bytes it always was.

```
rectilis check chip.oas --space 68/20:0.15um --findings drc.jsonl
rectilis render chip.oas --box 0,0,200000,200000 --png drc.png --annotate drc.jsonl
```

Write a view document: the box (the top cell's box when `--box` is left out), the cell (`--top`),
the depth (`--depth N` or `all`), the layers to hide (`--hide 1/0,2/0`) and the layer properties
file its layers are drawn from (`--lyp FILE`, named by its path and its bytes as the layout is, and
read whole first, so a file that is not one is refused). Without `--out` the
document is printed. The same arguments always give the same bytes, and the file is named by the
hash its index holds as well as by its path, which is written relative to the document's folder
when the layout is inside it, so the pair can be moved or sent together. This is how a script or an
agent hands a person a place to look: the viewer opens it with `rectilis-view --view v.json`.

```
rectilis view chip.oas --box 1000,2000,5000,6000 --hide 1/0 --out here.json
rectilis render --view here.json --png here.png
```

`--at PLACE` finds the place instead, as the viewer's Go to field does: `x,y` is a point and
`x1,y1,x2,y2` a box, each coordinate a whole number of database units (`1200` or `1200dbu`) or a
length (`350nm`, `12.5um`, taken to the nearest unit); anything else is a name. A name is every
placement of the cell so called under the top, and every text label of that string or, ending in
`*`, of that prefix; both are listed, since a name that is a cell and a label is two places. A
point or a label is shown in a square ten micrometres across, a placement framed among its
neighbours so that it takes a third of the view, and a box as it is. With `--box` as well, the view
is the size of that box, centred on the place.

A name that names nothing fails with `place_not_found`, as does one whose search reached its limit
before it found anything, which the message says. One that names several fails with
`several_places`, as does one place found by a search that stopped short, since there may be
others; the message names the first ten, and under `--json` the error object lists every
place under `places`, each with the `pick` number `--pick N` takes, and says under `truncated`
whether there may be more than those listed, a hundred of each kind at most. With `--out`, the `--json` report
says under `at` which place the view is of.

```
rectilis view chip.gds --at VDD --json            # several_places: the VDD labels, numbered
rectilis view chip.gds --at VDD --pick 2 --out vdd.json
rectilis view chip.gds --at 1200um,850um --box 0,0,20000,20000 --out here.json
```

`--against B` names a second layout the view compares the file against: the document carries it
as `against`, by path and content hash as it carries the file, and `render --view` of such a
document draws the difference of the two, computed over the view's box by the walk `diff` makes,
in the pieces `diff --findings` writes, before the picture is drawn, on the layers the view shows:
a layer it hides, in either file, is not coloured by its difference. It is the viewer's walk of a
window, with its options but without its bound: `--memory-budget` governs the picture alone. By
default it shows both layouts at once: the picture of the first is taken seven tenths of the way to the background, so what the two share is there to
read the change against, and over it each piece is filled at three quarters strength and outlined
in its side's colour - orange (`e69f00`) for what only the file covers, which B removed, and blue
(`0072b2`) for what only B covers, which it added. The two stay apart for a reader who cannot
tell red from green, and in grey, since the orange is the lighter. All the first side's pieces
are drawn before the second's, so where they overlap the picture does not depend on the walk's
order. `--show one` draws the first layout in its own colours instead, with every piece outlined
in red as `--annotate` outlines a check's findings, and the document carries `"show": "one"`;
`both` is not written, so a document showing both is one a build from before the field reads.
The `--json` report says under `difference` how the two were shown (`show`), how many pieces
there were, under `first` and `second` each side's file, piece count and colour, and whether the
comparison was `complete`; a second file whose bytes are not the ones the view names is refused
as the first file is, and so is one without the cell the view shows. `--index`
names the first file's index; the second keeps its own, beside it or in the cache, or in
`--index-dir` with the first's.

```
rectilis view rev1/chip.gds --against rev2/chip.gds --at 1200um,850um --out review.json
rectilis render --view review.json --png review.png
```

`--add LIST` adds the view to the end of a list of views, making the list when there is none, so
an agent walking a layout for a person writes down each place it finds and hands over the one
file. The entry is the view document whole; `--name` names it (one line; the `--at` place when left
out, with `#N` for a `--pick`, else `view N`) and `--note` gives it a line of note. Its paths are
written relative to the list's folder when the layouts are inside it, as `--out` writes a view's,
whether or not `--out` writes the view as well. The entries already in the list are written back
exactly as they were, so adding from another folder, or while a layout an entry names is away,
changes no other entry. A list named through a link is the list the link names: its folder is the
one relative paths are read against, and it is replaced there, leaving the link a link. A path an
entry holds is written back as the text it was, so `../chip.gds` stays relative whether or not
the layout is there. Without
`--out` nothing is printed but the report, which says under `list` the entry's number and name. A
single view document given as the list is refused as one, and never added to. Several runs adding
to one list at once, by any of its names, each wait for the one before, so none loses its entry:
they lock `.<list name>.lock` beside the list itself, a file that is left there. Two hard links to
one list are two lists to this lock, and the first add makes them two files. The viewer's Save
bookmarks takes the same lock, and keeps what was added this way since it read the list (see
[viewer.md](viewer.md)).

```
rectilis view chip.gds --at VDD --pick 2 --add review.views.json --note "the strap is narrow"
rectilis view chip.gds --at 1200um,850um --name "pad ring corner" --add review.views.json
rectilis render --views review.views.json --out review
```

Measure the width or the gap at a point, with the two edges that face each other across it, on each
layer of `--layers` (every layer with a shape within 1,024 database units of the point when it is
left out). `--at` is a point as `view --at` reads one: `x,y` in database units or with `nm` or `um`.
`--top` and `--depth N` (or `all`) say which shapes count. The answer is the engine's `measure_at`,
the one Python and C give and whose search the viewer's `W` runs, in the metric `check` uses: the
side of the widest square that lies in the layer (or in its gaps) and covers the unit square up and
right of the point. So a width `d` is where `check --width` of `d + 1` reports the point and `d`
does not, and a gap the same with `--space`. The report lists `pairs`, one per layer, widths first:
`kind` (`width` or `gap`), `layer`, `distance` in database units and as `distance_um`, and `first`
and `second`, each edge as two points, lower end first, the left or lower edge first. Each edge is
cut to the square the answer was read in, which reaches past the point by more than the distance on
every side (at least 1,024 database units, or the reach when that is less): an edge that runs on
past that square is reported only as far as it. A layer that cannot be measured is listed under
`unmeasured` with `why`: `off_axis` when a shape near the point has a slanted edge, `beyond_reach`
when the width or gap is wider than `--reach` (a length, `131072dbu` by default; one that comes to
no database units is refused with `invalid_argument`, as it is from Python and C) or nothing bounds
it. The polygons one look reads are held to an eighth of `--memory-budget` (`budget_exceeded` past
it). A gap open to empty space is read out to the reach before it is said to be one, and what that
costs grows with the square of the reach.

```
rectilis measure chip.gds --at 1200um,850um --layers 68/20 --json
rectilis measure chip.gds --at 120,40 --layers met1 --reach 20um
```

## Recording a session and replaying it

`RECTILIS_RECORD=<session.jsonl>` in the environment appends every call after it to a session, one
JSON line each with the arguments, the working folder, what the call read, its exit code, a hash
of what it printed and a hash of each file it wrote. How a command is typed and what it prints do
not change, so an agent sets the variable once. `rectilis replay` runs every call again in a fresh
folder and compares the bytes; the report names the first call that did not reproduce and how,
and a file a call read that has changed since is reported as that rather than as a different
output. Exit 0 says the session reproduced and 4 that it did not. `--out <dir>`, empty or not
there, keeps what the calls wrote to look at; without it a temporary folder is used and removed.
The session's format, and the few fields of a report replay does not compare (timings, the
process's memory, where the index is kept), are in [replay.md](replay.md).

```
export RECTILIS_RECORD=$PWD/session.jsonl
rectilis view chip.gds --at VDD --pick 2 --out vdd.json
rectilis render --view vdd.json --png vdd.png
unset RECTILIS_RECORD
rectilis replay session.jsonl --json
rectilis replay session.jsonl --out replayed
```
