# The viewer

`rectilis-view` draws a layout from the same index as the CLI: what it shows and when, its
controls, how it splits its memory budget, and which platforms are tested. The
[README](../README.md) has the short version. It reads the file it is given and never uploads it
anywhere.

```
cargo run --release -p rectilis-viewer --bin rectilis-view -- FILE [--memory-budget BYTES]
    [--threads N] [--index PATH] [--lyp FILE] [--findings FINDINGS.jsonl] [--against FILE]
cargo run --release -p rectilis-viewer --bin rectilis-view -- --view VIEW.json [...]
cargo run --release -p rectilis-viewer --bin rectilis-view -- --views LIST.json [...]
```

`--view` opens the layout a view document ([view.md](view.md)) names and shows it where the
document says: its cell, depth, hidden and recoloured layers, rulers and box. File > Save view
writes the view beside the layout as `<file>.view.json`, as `rectilis view --out` writes one: through
a link to the file it names, replaced whole. A `<file>.view.json` that is one of the layouts open,
by a link or another name, is refused and left as it was, and so is a file there that is neither
empty nor a view document. File > Copy view puts the same document on
the clipboard, to paste into a review comment or an issue. Both wait until the index is ready,
because the document names the file by the hash the index holds of it. A view taken of other bytes
is still shown, on the file that was opened, and a banner says the two differ.

**Moving about a hierarchy.** Click a placement, or a shape inside one, and press `E` (View > Look
into the placement): the cell it places is drawn in full colour and the rest of the top dimmed
around it, and the view is fitted to that cell. `U` (Look out one level) goes back up a placement,
to the top at the last. `H` (Hide the cell) hides the cell of what was clicked, and everything
below it; View > Show every cell shows them all again, and the cell list in the cells panel (folded under its heading until opened) hides
or shows any cell by its row. The cell list has every cell under the top with how many times it is
placed under it and how many shapes it holds of its own, sorted by name, box area, placements or
shapes. `#` (Grid) shows a grid, its step a 1, 2 or 5 times a power of ten that puts its lines 32
pixels apart or more, and a ruler snaps to it where it does not snap to a shape. `Cmd+[` and
`Cmd+]` (Back and Forward) go to the view before and after: each look, hide, show and grid
change keeps the view it leaves, and the view gone back to is that document whole. All of these
are in the view document ([view.md](view.md), version 2), so Save view, Copy view and the bookmarks
keep them, and `rectilis render --view` draws them as the window does; the cell looked into and
the hidden cells are found once the index is ready. Until then, as after a file changed on disk is
reloaded, the preview draws the whole top once, nothing dimmed and nothing hidden, and a
banner says the look waits for the index; it goes once the index is ready and the look is drawn.

**Bookmarks.** `M` (Tools > Add bookmark) adds the view on screen to the end of the Bookmarks
panel, along the foot of the window, as `Bookmark N`; once the index is ready, as Save view waits
for it. The current bookmark's name and note are edited in the fields above the list, and Up, Down
and Delete move it or take it out. A click on a row goes to it, and `]` and `[` (Tools > Next
bookmark, Previous bookmark) walk the list, stopping at either end: each is shown as a view
document opened is, framed on its box with its cell, depth, layers and rulers, the layers first put
back as the file opened shows them so a bookmark looks the same whichever came before it. A
bookmark of another layout opens that layout, one comparing two opens both, and a second layout
open that it does not name is closed. A bookmark taken of other bytes than the file holds says so
in the banner a view document's does, at once when the file is already open. File > Save
bookmarks writes the list ([view.md](view.md), a list of views) to the path in the panel, or beside
the layout as `<file>.views.json`, with each layout named relative to the list's folder. It saves
under the lock `rectilis view --add` takes, and only over the list the panel last opened or saved
there: views added to that file since, as `rectilis view --add` adds them, are kept after the
bookmarks, shown in the panel, and the panel says how many. A file that changed in any other way,
or a list the panel did not read, is not written: the panel says so and how many views it holds,
and Save again replaces it with the bookmarks, while Open shows it instead. File >
Open bookmarks…, or `--views` on the command line, reads one, from the viewer or from
`rectilis view --add`, and goes to its first bookmark. A row names its layout when that is not the
one on screen. Tools > Bookmarks panel shows or hides the panel. A list changed since it was
opened or saved says `(not saved)` in the panel, and opening another list or closing the window is
refused once with the panel saying so: done again, it drops the changes.

A file can also be opened from the File bar at the top of the window, and a `.lyp` layer
properties file from the bar above the layer panel (or with `--lyp`). The first tab of the file
gives each layer it names its name, fill colour, stipple (a bitmap of up to 32 by 32 pixels, built
in or the file's own), outline colour, width and line style (dashes, dots, a dash and a dot, or the
file's own pattern, laid from the window's top left as a stipple is), and visibility; a group
gives its members what they leave out, and a hidden group hides its members.
Loading a second file puts it in the first one's place: what only the first gave goes, and what
was changed in the panel stays for the layers the second does not name.
A view saved while one is loaded names it, so `rectilis render --view` draws the same look; a
view that names none leaves the loaded file in place, a file the reader loaded being the reader's
choice, and `rectilis render --view --lyp` with the same file draws what the window shows.
`--lyp` given with `--view` or `--views` is loaded first and wins over the layer file of every
view shown from them, until another file is loaded in the window.
An outline is drawn over the fills, as `render` draws it, by the same rules; changing which
layers have one, or how wide, builds the tiles again. A polygon under four pixels across on
screen gets no outline, in the window as in `render`.
Every copy of an array on an outlined layer is outlined, as `render` outlines it, and is still
drawn instanced: its first copy's edges are kept once and drawn once for each copy, so an
outlined array costs a tile's memory and the GPU about what an array without outlines does.

`--findings` (or File > Open findings…, which puts the keyboard in the panel's own path field)
lists the findings of a `rectilis check --findings` file in a panel along the foot of the window:
one row a finding, with its review mark (`v` visited, `!` important, `w` waived), its category and
rule, its cell when that is not the top, its area in square micrometres and its box. Beside the
rows is the run's tree: Every finding first, then each category with the categories and rules
filed under it, indented one step under its parent, each with how many findings are at or under
it. A click on a branch narrows the rows to it - a category and everything under it, or one rule -
and a click on the branch shown widens them to every finding again. A click on a row frames the finding and outlines its rings,
holes too, in the red `rectilis render --annotate` draws them in. The view is centred on the
finding and spans three times its box each way, so the box takes a third of the view on the side
that fills first and the shapes round it are in sight; a gap a fraction of a micrometre across is
shown among its neighbours rather than across the whole canvas. Each way the view spans no more
than the top cell, unless the finding itself does, so a large finding is shown whole without empty
space past the layout, and a finding of a few database units stops at the finest zoom the viewer
has. `N` and `P` (Tools > Next finding, Previous finding) walk the list,
stopping at either end, and the list scrolls to the row. Only the rows in sight are laid out, so a
file of 100,000 findings scrolls as one of ten does. A line that is not a finding is refused, with
its line number, as the command line refuses it. The findings stay listed when another layout is
opened: they are in the coordinates of the top cell they were checked under. Closing the panel
puts them away: the outline goes, and `N` and `P` do nothing until the panel is opened again.

A finding read from another tool's run (`rectilis results import`) may be drawn in a cell other
than the top, in that cell's coordinates. It is framed and outlined where the cell is placed under
the top, found as a go-to of the cell's name finds it; a cell placed more than once is shown in the
first placement found, and the panel says how many there are, and one not placed under the top is
not shown, with a line saying so. One chosen before the index is built is shown once it is. Where a
cell is placed belongs to the layout: with the other of two layouts shown, or the file opened again
after it changed, the finding is looked for again there, and the view stays where it is.

Choosing a finding marks it visited in the review beside the findings file (`run.review.jsonl` for
`run.jsonl`), and Visited, Important and Waive set a flag, with the note and the name in the
panel's fields. A visited mark is written only for a finding the review does not already hold, as
the file is when the mark is made, so it never takes the place of a flag set in this window or
another; a flag is written as it is, and the later one stands. Looking through a run makes no
file: until there is a review, the visited marks are held, and written with the first flag set.
Nothing is added to a review that does not read or to a file of another kind, and the panel says
why.

`--against FILE` (or File > Compare against…, which puts the keyboard in the file field; its
Against button opens what is typed there as the second layout) opens a second layout to compare
the first against: a revision of the same design, with its own index. The view stays where it is,
and the difference of the two over the window on screen is computed on a thread of its own by
the walk `rectilis diff` makes, once both indexes are built, and again when the window moves, the
one before it cancelled, in the pieces `rectilis diff --findings` writes: one per connected piece
per layer per side. It reads at most a quarter of the queries share of the memory budget of
geometry from the two files, charged to that share while it runs: a window holding more is said
to be too large in the status bar and nothing is drawn for it, rather than the difference of the
part read so far; zooming in brings it back.

Both layouts are shown at once, which is how a second layout opens: the layout on screen is taken
seven tenths of the way to the background, so what the two share is there to read the change
against, and over it each piece is filled at three quarters strength and outlined in the colour
of the side that alone covers it - orange for what only the first layout covers, which the second
removed, and blue for what only the second covers, which it added. The two stay apart for a
reader who cannot tell red from green, and in grey, since the orange is the lighter. The first
side's pieces are drawn before the second's, as `rectilis render --view` draws them, and by the
rules it draws them by: the pixels a piece fills (those whose centres it covers, or the nearest
one where it covers none), the row or column just inside the piece that each edge of its outline
is on, the nine-pixel box round a piece under four pixels across, the strength of the dimming and
of the fills to the byte, and the findings' red drawn over all of it. So at the same box and size
the difference on screen is the picture's, pixel for pixel. What is not shared is the layout under
it, which the viewer draws as the GPU covers it, within what the golden images allow, and a
window with a large difference: past 65,536 rectangles the viewer fills no more pieces and only
outlines them, and past 65,536 edges it draws each further piece as its box, and the status bar
says when it has, where the picture draws every piece in full. A legend at the top of the layers panel
gives each colour with the file it stands for, and the status bar says how many pieces are only
in each, by name. A window the two share in full is dimmed with nothing over it. A layer hidden in
the layers panel hides its difference too; every layer is compared, so showing it again brings its
pieces back at once.

`D` (View > Both layouts at once) goes to one layout at a time and back. One at a time, the
difference is outlined in the findings' red over the layout in its own colours, and `B` (View >
Show the other layout) shows the second layout at the same place, cell and depth, and again the
first: the layers keep the first layout's colours, layer for layer, and a layer hidden on one
stays hidden on the other, so what moves when `B` is pressed is what changed. `B` works with both
shown too, and changes only which layout is dimmed underneath. The status bar names the two, which
is shown, and how many pieces differ in the window, or that the comparison is not complete when a
layer could not be compared. The cell on screen is compared by name: a second layout without it
is not compared, and the status bar names the file that lacks it, as does a second layout whose
index could not be built. Save view writes the second layout into the document as `against`,
beside the first layout whichever is shown, with `"show": "one"` when one is shown at a time, and
`--view` of such a document opens both and shows them as it says; a second layout holding other
bytes than the document names is said in a banner, as the first is.

**What you see, and when.** On a cold open (no index yet) the viewer shows a preview at once and
builds the index in the background; the full view takes over when the index is published. On a
warm open (the index exists) the full view comes straight away. Each index is where the CLI
would keep it: `--index` names the first file's, and with `$RECTILIS_INDEX_DIR` set every file
opened, the second layout included, has its index in that directory and nothing beside it
([index-file.md](index-file.md)).

- *Strict OASIS with `S_BOUNDING_BOX`* (for example a `rewrite --strict --bounding-boxes` file):
  the top cells' outlines come from the name tables alone, in about 0.04 s on the 10 GB files.
  Small cells are decoded by a prepass and drawn exactly; larger visible cells are decoded on
  demand (hierarchical 10 GB file: top cells decoded at 1.07 s).
- *A flat file* (one huge cell): the outline first, then the scan's density coverage once the
  build's scan has passed (12.6 s on the 10 GB flat file), until the index is ready.
- *Other OASIS and GDSII*: outlines and shapes appear as cells are scanned and decoded; nothing
  exact is drawn for a cell before it is decoded.
- *Warm*: the whole die complete in 1.98 s (hierarchical 10 GB) and 0.60 s (flat 10 GB), median of
  three runs.
- A cold build of a 10 GB file takes 30 to 40 minutes (half the budget goes to it); Caravel takes
  a few seconds.

**Controls.** The File, View, Tools and Help menus list every command with its key, and Help >
Keys and mouse (`?`) lists them with the mouse gestures; both come from one table
(`crates/rectilis-viewer/src/ui/commands.rs`).

- Drag to pan; scroll or pinch to zoom about the pointer.
- Right-drag (or Option/Alt-drag) a zoom box: down and right, or any way but up-left, zooms into the
  box; up and left zooms out by the same factor, so the two undo each other. `Esc` drops the box.
- `F` or `Home` fits the top cell; Cmd (Ctrl) `=` and `-` zoom about the middle; the arrow keys move
  a quarter of the window.
- Depth (how many levels below the top are opened; `0` is the top's own shapes): `0`-`9` go to that
  level, `=` (or `+`) and `-` one level deeper or shallower, `*` every level. The status bar shows it
  against the top's own depth, such as `Levels 3 / 7` or `Levels all (7)`; `=` stops at the bottom.
  Depth keys never move the view and zoom never changes the depth (`docs/adr/0003`). A cell drawn
  as a box at the depth cut shows its name at the box's bottom left corner, in the depth cut's
  colour, wherever the box on screen holds the name as the font lays it out; the names count with
  the text labels against what a tile keeps. No text prints over another: text labels are placed
  first, then the names of the largest boxes, each top to bottom and left to right, and a text that
  would print over one already placed is left out. The order does not follow the view, so a pan
  does not change which of two texts is shown.
- `R` turns the ruler on and off: drag to measure, with the end snapped to the nearest vertex, else the
  nearest edge, of a visible layer (hold Shift for no snap). `Esc` clears the rulers. While the ruler
  is on, the pointer is a crosshair and the status bar says so. The snap is the engine's search
  (`rectilis_index::pick::snap_with`), run on a thread of the viewer's, so a script that snaps a
  point gets the point the viewer would. A view's chains, angles and boxes ([view.md](view.md)) are
  drawn in the ruler's colour and written back when the view is saved, in the order the view had
  them among its distances, at most 16 measures of every kind together; the ruler itself draws
  distances only.
- `W` measures the width or the gap at the pointer (the middle of the canvas when the pointer is off
  it) on each layer shown, at the depth shown: the engine's `rectilis_index::pick::measure_with` over
  the viewer's source, the search `rectilis measure`, Python's `measure_at` and C's
  `rectilis_measure_at` answer with, run on a thread of the viewer's. The status bar gives each
  layer's width or gap in dbu and µm, or why a layer was not measured, and the two edges facing
  across each are drawn in the ruler's colour. `Esc` clears it.
- A click (with the ruler off) selects what is under the pointer, within three pixels, on a shown
  layer and at the depth shown: a shape, or a placement drawn as a box at the depth limit or holding
  nothing under the pointer. The selection is outlined in white and the Inspect panel gives its
  layer (with the file's name for it), the cell that holds it, the path of placements from the top
  (each with its repetition copy and transform), its box and its area. Every placement of that cell
  under the top is outlined in magenta as the placement search finds it, and the cells panel lists
  them. The panel lists the other hits under the pointer, nearest and smallest first, to choose
  from. `Esc` lets the selection go. A pick reads only the tiles and placements near the pointer
  and stops at the query budget, so a click on a 10 GB flat cell costs what one on a small file
  does. Element properties are not kept by the index, so the panel cannot show them; a preview has
  no stored placements, so a click selects nothing until the index is built.
- Cmd (Ctrl) `O` puts the keyboard in the path field.
- `G` (View > Go to…) puts the keyboard in the Go to field at the foot of the window, which takes
  what `rectilis view --at` takes: `x,y` or `x1,y1,x2,y2`, in database units or with `nm` or `um`,
  a cell's name, or a text label (`VDD`, or `VDD*` for every label that starts so). Enter goes
  there: a point or a label in a square ten micrometres across, a placement framed among its
  neighbours as a finding is, a box as it is, each with the margin every fit leaves. The place gone
  to is outlined in the colour of a placement picked from the cells panel's search, a point or a
  label as a small square, until the next go-to or `Esc`. A point or a
  box is gone to at once, in a preview too; a name is looked for on a thread of its own, charged to
  the queries share, and only once the index is built. A name that is several places (a cell placed
  more than once, a label found more than once, or a cell and a label of the same name) lists them,
  a hundred of each kind at most, and a click on a row goes there; a name nothing has says so.
- The layer panel (left) shows, hides and recolours layers; the Cells toggle shows the cell tree
  and its search.

**`--memory-budget`** bounds the live heap of the whole process (default 2 GiB, minimum 1 GiB).
It is split: half for the background index build, an eighth each for tile scenes, GPU buffers and
textures, and queries in flight, and a sixteenth each for the shared query cache and the skeleton
(the preview's cells and placements). Every cache is bounded in bytes by its share.

**Platforms.** macOS (Metal): tested, GPU required by the gate. Linux: tested in a container on
Vulkan through Mesa's software driver (`scripts/linux-gate.sh`; aarch64 only on the owner's
machine). Windows: type-checks and lints for the target (`scripts/windows-check.sh`, nothing
linked); not yet built or run.

**Saving over an open layout on Windows.** The index reads a cell too big to tile from the layout
itself, so the viewer keeps the layout mapped for as long as it shows it. Windows refuses to
truncate or replace a file that is mapped: another program that saves over the open layout, in
place or by writing a new file and renaming it over the old one, fails ("The requested operation
cannot be performed on a file with a user-mapped section open", or "Access is denied"). Renaming
the open layout aside is allowed. To change a layout the viewer has open, save it under a new
name and open that, rename the open file aside first (as an editor that keeps a backup does),
or close it in the viewer before saving. After a rename aside the banner offers a reload, which
opens the new file. On macOS and Linux a save that writes a new file and renames it over the old
one works while the viewer has it open; a save in place is not safe there either
([limits.md](limits.md)).

The viewer's measured rows, and each M3 gate stated as met or not met, are kept in the owner's
notes outside this repository; [bench/README.md](../bench/README.md) says how `bench/view.sh`
produces them, and how `--record DIR` writes a headless run's frames as PNGs with their times
(what the README's animations are made from).
