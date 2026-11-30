#!/usr/bin/env python3
"""Draw every operation the geometry surface has, by running it.

    python3 scripts/gallery.py              write docs/gallery.md and say what it holds
    python3 scripts/gallery.py --check      fail if the written page is not what this produces
    python3 scripts/gallery.py --standalone write one HTML file that opens on its own

Needs the extension importable: `scripts/py-smoke.sh` builds it, or
`cd crates/rectilis-py && cargo build --release` and point PYTHONPATH at a directory holding the
library renamed `rectilis.so`.

A reference that lists names answers "what is it called". It does not answer "what does it do to a
shape", which is the question somebody asks before they know the name, and the answer is a
picture. So every figure on the page is the operation's own output: the inputs below are given to
the installed library, the result is read back through `rings`, and both are written as SVG. A
drawing made by hand would be a drawing of what somebody believed the operation does, and would go
on saying it after the operation changed. These cannot: run it against a build where `shrunk`
erodes the wrong way and the picture is wrong on the page.

The numbers under each figure come from the same call, so a reader can check the picture against
them without running anything.
"""
from __future__ import annotations

import argparse
import html
import itertools
import pathlib
import re
import sys

try:
    import rectilis
except ImportError:  # pragma: no cover - the message is the point
    sys.exit(__doc__.split("\n\n")[1].strip())

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "gallery.md"

# --------------------------------------------------------------------- shapes

BOX = [(0, 0), (100, 0), (100, 100), (0, 100)]
WIDE = [(0, 0), (160, 0), (160, 60), (0, 60)]
EL = [(0, 0), (120, 0), (120, 40), (40, 40), (40, 120), (0, 120)]
RIGHT = [(60, 20), (180, 20), (180, 120), (60, 120)]
TWO = [[(0, 0), (60, 0), (60, 60), (0, 60)], [(90, 0), (150, 0), (150, 60), (90, 60)]]
RING = [
    [(0, 0), (160, 0), (160, 160), (0, 160)],
    [(50, 50), (110, 50), (110, 110), (50, 110)],
]
# A block with a thin tail, so that a width rule and an opening have something to find. A shape
# whose every part passes draws a picture identical to its input, which says nothing.
BLOCK = [(0, 0), (160, 0), (160, 80), (0, 80)]
TAIL = [(160, 30), (240, 30), (240, 50), (160, 50)]
STEP = [(0, 0), (60, 0), (60, 30), (120, 30), (120, 90), (0, 90)]

DIAMOND = [(80, 0), (160, 80), (80, 160), (0, 80)]
WEDGE = [(0, 0), (120, 0), (80, 40), (0, 40)]
OCT = [(40, 0), (100, 0), (140, 40), (140, 100), (100, 140), (40, 140), (0, 100), (0, 40)]

# --------------------------------------------------------------------- drawing

WIDTH, HEIGHT, PAD = 260, 190, 14


def rings_of(thing):
    """The outline of whatever came back, in whole units and as lists of points.

    An octilinear region answers in halves, because the extreme point of one can be where two
    diagonal edges cross. The pictures are drawn at a scale where a half unit is well under a
    pixel, so they are halved here and nothing is lost that could be seen.
    """
    if hasattr(thing, "rings"):
        halves = isinstance(thing, rectilis.OctRegion)
        return [[(x / 2, y / 2) if halves else (x, y) for x, y in ring]
                for ring in thing.rings()]
    return [list(ring) for ring in thing]


def extent(groups):
    points = [p for group in groups for ring in group for p in ring]
    xs = [p[0] for p in points] or [0]
    ys = [p[1] for p in points] or [0]
    return min(xs), min(ys), max(xs), max(ys)


def svg(before, after, label="", probe=None):
    """The input as an outline, the result filled, both to the same scale.

    One figure says one thing - this shape, that answer - so the two are drawn over each other
    rather than side by side, and the result is the solid one. The y axis is flipped because a
    layout counts up and a screen counts down.

    `probe` is the second region of an operation that relates two of them. Without it the figure
    of a selection is unreadable: the answer is some of the input and nothing on the page says
    what it was selected against. It is drawn in its own hatch so that no reader mistakes it for
    either the subject or the answer, and it is part of the extent, so it cannot fall off the
    frame.
    """
    groups = [g for g in (before, probe, after) if g]
    x1, y1, x2, y2 = extent(groups)
    span = max(x2 - x1, y2 - y1, 1)
    k = (min(WIDTH, HEIGHT) - 2 * PAD) / span
    ox = (WIDTH - (x2 - x1) * k) / 2 - x1 * k
    oy = (HEIGHT - (y2 - y1) * k) / 2 + y2 * k

    def path(rings):
        out = []
        for ring in rings:
            if not ring:
                continue
            pts = " ".join(f"{ox + x * k:.1f},{oy - y * k:.1f}" for x, y in ring)
            out.append("M " + pts.replace(" ", " L ", 1) + " Z")
        return " ".join(out)

    parts = [f'<svg class="op" viewBox="0 0 {WIDTH} {HEIGHT}" width="{WIDTH}" '
             f'height="{HEIGHT}" role="img" aria-label="{html.escape(label)}">']
    if probe:
        parts.append(f'<path class="probe" fill-rule="evenodd" d="{path(probe)}"/>')
    if before:
        parts.append(f'<path class="in" fill-rule="evenodd" d="{path(before)}"/>')
    if after:
        parts.append(f'<path class="out" fill-rule="evenodd" d="{path(after)}"/>')
    parts.append("</svg>")
    return "".join(parts)


# --------------------------------------------------------------------- the operations

def region(*polygons):
    return rectilis.merge([list(p) for p in polygons])


def oct_region(*polygons):
    return rectilis.boolean_oct([list(p) for p in polygons], [], "or")


def measure(r):
    if isinstance(r, rectilis.OctRegion):
        return f"`area_eighths` {r.area_eighths}, `perimeter` {r.perimeter}"
    return f"`area` {r.area}, `perimeter` {r.perimeter}, `rects` {len(r.rects())}"


def case(call, says, shown, result, before=None, shows=(), unchanged="", probe=None):
    """One figure: the call as a reader would write it, what it does, and what it answered.

    `shows` names the methods this figure is the picture of, which is what `--check` holds the
    page to: a method with no figure and no entry in `NOT_DRAWN` fails, so an operation added to
    the surface cannot quietly have no picture.

    `unchanged` is for the handful of figures whose answer is their input - the ones that show how
    a region is made - and says why. Everywhere else an answer equal to the input, or an empty
    one, means the example was chosen badly and the figure demonstrates nothing; three were like
    that on the day this page was written, and the reader cannot tell a rule that found nothing
    from a rule that does nothing.
    """
    return {"call": call, "says": says, "shown": shown, "result": result, "before": before,
            "shows": (shows,) if isinstance(shows, str) else tuple(shows),
            "unchanged": unchanged, "probe": probe}


# What the surface carries that no figure draws, and why. A method missing from here and from
# every `shows` fails the check.
NOT_DRAWN = {
    "area": "a number, printed under every rectilinear figure",
    "area_eighths": "a number, printed under every octilinear figure",
    "perimeter": "a number, printed under every figure",
    "perimeter_approximately": "the same boundary as `perimeter`, as one number instead of the "
                               "exact pair",
    "bbox": "a box, and the figures are drawn to it",
    "bbox_halves": "a box, and the figures are drawn to it",
    "is_empty": "true or false; the figure that would show it is a blank square",
    "rects": "the decomposition, counted under every rectilinear figure",
    "trapezoids": "the decomposition, counted under every octilinear figure",
    "rounded": "whole-unit outlines for a caller writing a region out, not a change to the shape",
    "components": "drawn, as the pieces of one region in one figure",
}


def catalogue():
    groups: list[tuple[str, str, list]] = []

    box = region(BOX)
    two = rectilis.merge([list(p) for p in TWO])
    # A hole is a cut, not a second polygon: merge takes the union of what it is given.
    ring = rectilis.boolean([list(RING[0])], [list(RING[1])], "not")

    groups.append(("Making one", """A region is an area, not a list of shapes. It arrives from a
layer of a layout, or from polygons given straight to the engine, and from then on every operation
below takes one and answers with another.""", [
        case("rectilis.merge([box])", "One polygon, taken as an area.",
             rings_of(box), measure(box), [BOX], shows="merge",
             unchanged="this is how a region is made"),
        case("rectilis.merge([left, right])",
             "Two polygons are one region. Overlapping ones merge; separate ones stay two pieces.",
             rings_of(two), measure(two), [list(p) for p in TWO], shows="merge",
             unchanged="this is how a region is made"),
        case('rectilis.boolean([outer], [hole], "not")',
             "A ring. A hole is cut, not merged in - two polygons given to merge are a union.",
             rings_of(ring), measure(ring), [list(p) for p in RING], shows="boolean"),
    ]))

    a, b = [BOX], [list(RIGHT)]
    booleans = []
    for op, said in (("or", "Everything either covers."),
                     ("and", "Only what both cover."),
                     ("not", "What the first covers and the second does not."),
                     ("xor", "What exactly one covers - the difference between two layers.")):
        r = rectilis.boolean(a, b, op)
        booleans.append(case(f'rectilis.boolean(a, b, "{op}")', said, rings_of(r), measure(r),
                             [BOX, list(RIGHT)], shows="boolean"))
    groups.append(("The four booleans", """Each operand is the union of its polygons, which is
what a layer of a layout means. Integer arithmetic throughout, so the area of the answer is exact
rather than nearly right.""", booleans))

    grown = box.grown(25)
    shrunk = box.shrunk(25)
    opened = region(BLOCK, TAIL).opened(20)
    groups.append(("Sizing", """Growing and shrinking by a whole number of database units.
Opening is a shrink followed by a grow, which takes off anything narrower than the amount and
leaves the rest where it was.""", [
        case("region.grown(25)", "Out by 25 on every side.", rings_of(grown), measure(grown),
             rings_of(box), shows="grown"),
        case("region.shrunk(25)", "In by 25 on every side.", rings_of(shrunk), measure(shrunk),
             rings_of(box), shows="shrunk"),
        case("region.opened(20)", "A shrink and a grow: the thin tail does not come back.",
             rings_of(opened), measure(opened), [BLOCK, TAIL], shows="opened"),
    ]))

    tailed = region(BLOCK, TAIL)
    thin = tailed.narrower_than(50)
    wide = tailed.at_least_wide(40)
    gaps = two.gaps_narrower_than(40, (-20, -20, 170, 80))
    inner, outer = region(BOX), region([(-30, -30), (130, -30), (130, 90), (-30, 90)])
    short = inner.not_enclosed_by(outer, 20)
    groups.append(("The rules", """Each answers with the **region where the rule is broken**, not
with a yes or a no, so what comes back can be drawn, measured and counted. A check runs these over
a whole layout and calls each connected piece a finding.""", [
        case("region.narrower_than(50)", "Where the shape is thinner than 50 - the width rule.",
             rings_of(thin), measure(thin), rings_of(tailed), shows="narrower_than"),
        case("region.at_least_wide(40)", "The other way round: where it is at least that wide.",
             rings_of(wide), measure(wide), rings_of(tailed), shows="at_least_wide"),
        case("region.gaps_narrower_than(40, within=box)",
             "The space between the two pieces, where it is under 40 - the spacing rule.",
             rings_of(gaps), measure(gaps), [list(p) for p in TWO],
             shows="gaps_narrower_than"),
        case("inner.not_enclosed_by(outer, 20)",
             "Where the inner layer is not 20 inside the outer one - the enclosure rule.",
             rings_of(short), measure(short), rings_of(inner) + rings_of(outer),
             shows="not_enclosed_by"),
    ]))

    # Three squares, two of them meeting at a corner. A corner touch is connected, so this is
    # two pieces and not three, which is the rule a reader needs and two obvious boxes do not
    # teach.
    CORNER = [[(0, 0), (60, 0), (60, 60), (0, 60)],
              [(60, 60), (120, 60), (120, 120), (60, 120)],
              [(150, 0), (210, 0), (210, 60), (150, 60)]]
    corner = rectilis.merge([list(p) for p in CORNER])
    pieces = corner.components()
    without = box.without(region(RIGHT))
    clipped = region(EL).clipped((20, 20, 100, 100))
    groups.append(("Picking it apart", """What a region is made of. `components` is what lets a
rule's answer be counted: one violation is one piece however many rectangles hold it.""", [
        case("region.components()",
             f"Its connected pieces: {len(pieces)} here, not three. Two squares meeting at a "
             f"single corner are one piece, which is what lets a rule's answer be counted.",
             [r for p in pieces for r in rings_of(p)],
             " · ".join(f"piece {i + 1} area {p.area}" for i, p in enumerate(pieces)),
             rings_of(corner), shows="components",
             unchanged="the pieces hold the same area; what the figure adds is the count below"),
        case("region.without(other)", "The part of it the other does not cover.",
             rings_of(without), measure(without), rings_of(box) + [list(RIGHT)],
             shows="without"),
        case("region.clipped((20, 20, 100, 100))", "Cut to a box.",
             rings_of(clipped), measure(clipped), [EL], shows="clipped"),
        case("region.rings()", "Its outline: anticlockwise outside, clockwise around a hole.",
             rings_of(ring), f"{len(ring.rings())} rings", None, shows="rings"),
    ]))

    # Three squares in a row, and two things to relate them to. The bar crosses the first two
    # and misses the third; the block overlaps the third and stops exactly on the second's edge,
    # which is the one input that tells `interacting` and `overlapping` apart in a picture.
    THREE = [[(0, 0), (80, 0), (80, 80), (0, 80)],
             [(110, 0), (190, 0), (190, 80), (110, 80)],
             [(220, 0), (300, 0), (300, 80), (220, 80)]]
    row = region(*THREE)
    bar = region([(40, 30), (160, 30), (160, 50), (40, 50)])
    edge = region([(190, 20), (250, 20), (250, 60), (190, 60)])
    lid = region([(-15, -15), (95, -15), (95, 95), (-15, 95)])
    met = row.interacting(bar)
    missed = row.not_interacting(bar)
    shared = row.intersected(bar)
    touched = row.interacting(edge)
    bit = row.overlapping(edge)
    clear = row.not_overlapping(edge)
    held = row.inside(lid)
    loose = row.not_inside(lid)
    groups.append(("Selecting by relation", """Which whole pieces of one region stand in some
relation to another. Every operation above answers with an area; these answer with a choice, and
that is what a derived layer is made of - the contacts that land on a pad, the tracks that leave
their well. The second region is drawn in its own hatch. Each pair holds every piece of the input
exactly once, so nothing is lost and nothing is counted twice.""", [
        case("region.interacting(bar)",
             "The pieces the bar reaches, each one whole. Not the overlap: the answer is the "
             "squares, not the strip across them.",
             rings_of(met), measure(met), rings_of(row), probe=rings_of(bar),
             shows="interacting"),
        case("region.not_interacting(bar)",
             "The pieces it does not reach.",
             rings_of(missed), measure(missed), rings_of(row), probe=rings_of(bar),
             shows="not_interacting"),
        case("region.intersected(bar)",
             "The plain intersection, for comparison: the overlap itself, which is what a "
             "selection is not.",
             rings_of(shared), measure(shared), rings_of(row), probe=rings_of(bar),
             shows="intersected"),
        case("region.interacting(block)",
             "Touching counts. The block stops exactly on the middle square's edge and shares no "
             "area with it, and the square is selected anyway - a single corner would do.",
             rings_of(touched), measure(touched), rings_of(row), probe=rings_of(edge),
             shows="interacting"),
        case("region.overlapping(block)",
             "The pieces that share area with it. The same block, and now the square it only "
             "touches is gone: this is the whole difference from `interacting`.",
             rings_of(bit), measure(bit), rings_of(row), probe=rings_of(edge),
             shows="overlapping"),
        case("region.not_overlapping(block)",
             "The pieces that share no area with it, the touching one among them.",
             rings_of(clear), measure(clear), rings_of(row), probe=rings_of(edge),
             shows="not_overlapping"),
        case("region.inside(lid)",
             "The pieces the other region covers entirely. Covered everywhere but one square "
             "unit is not inside.",
             rings_of(held), measure(held), rings_of(row), probe=rings_of(lid),
             shows="inside"),
        case("region.not_inside(lid)",
             "The pieces it does not cover entirely, including the ones it does not reach.",
             rings_of(loose), measure(loose), rings_of(row), probe=rings_of(lid),
             shows="not_inside"),
    ]))

    turned = region(EL).turned(90)
    mirrored = region(EL).mirrored()
    scaled = region(EL).scaled(2)
    moved = region(EL).translated(60, 30)
    groups.append(("Moving it", """A right-angle turn, a mirror and a whole-number magnification.
Anything else is refused rather than rounded: the nearest region to a thirty-degree turn is not
that turn, and an engine that answered anyway would be wrong quietly.""", [
        case("region.turned(90)", "A quarter turn anticlockwise.", rings_of(turned),
             measure(turned), [EL], shows="turned"),
        case("region.mirrored()", "Mirrored about the x axis.", rings_of(mirrored),
             measure(mirrored), [EL], shows="mirrored"),
        case("region.scaled(2)", "Twice the size; the area goes up four times.",
             rings_of(scaled), measure(scaled), [EL], shows="scaled"),
        case("region.translated(60, 30)", "Moved, and nothing else changes.",
             rings_of(moved), measure(moved), [EL], shows="translated"),
    ]))

    diamond = oct_region(DIAMOND)
    o_grown = diamond.grown(20)
    o_thin = diamond.narrower_than(60)
    o_wedge = oct_region(WEDGE)
    o_turned = oct_region(OCT).turned(90)
    o_without = diamond.without(oct_region([(80, 0), (160, 80), (80, 80)]))
    groups.append(("The octilinear engine", """The same operations where edges run at forty-five
degrees as well as along the axes. Coordinates are held doubled, so a crossing that lands on a
half unit is exact rather than rounded, and an area is reported in eighths for the same reason. A
perimeter is the pair `a, b` of `a + b * sqrt(2)`, which is exact where one number could not be.
A rectilinear engine cannot hold these shapes at all, so it cannot answer a width rule about
one.""", [
        case('rectilis.boolean_oct([diamond], [], "or")', "A diamond, held exactly.",
             rings_of(diamond), measure(diamond), [DIAMOND], shows="boolean_oct",
             unchanged="this is how an octilinear region is made"),
        case("diamond.grown(20)", "Sizing, with every slope kept.", rings_of(o_grown),
             measure(o_grown), rings_of(diamond), shows="grown"),
        case("diamond.narrower_than(60)",
             "The width rule on a diamond: the tips are narrow however wide it is across the "
             "middle, which is the rule working rather than misbehaving.",
             rings_of(o_thin), measure(o_thin), rings_of(diamond), shows="narrower_than"),
        case("wedge.rings()", "A sloped edge survives every operation as a slope.",
             rings_of(o_wedge), measure(o_wedge), [WEDGE], shows="rings",
             unchanged="an outline is the shape"),
        case("octagon.turned(90)", "A quarter turn, re-swept rather than relabelled.",
             rings_of(o_turned), measure(o_turned), [OCT], shows="turned"),
        case("diamond.without(half)", "Booleans, with a diagonal cut.", rings_of(o_without),
             measure(o_without), rings_of(diamond), shows="without"),
    ]))
    return groups


# --------------------------------------------------------------------- the page

STYLE = """<style>
.gallery { display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
  gap: 18px; margin: 18px 0 28px; }
.gallery figure { margin: 0; }
.gallery .op { width: 100%; height: auto; display: block; border: 1px solid currentColor;
  border-radius: 8px; border-color: color-mix(in srgb, currentColor 18%, transparent);
  background: color-mix(in srgb, currentColor 4%, transparent); }
.gallery .in { fill: none; stroke: currentColor; stroke-width: 1.2; stroke-dasharray: 4 3;
  opacity: 0.55; }
.gallery .out { fill: #2f6fd0; fill-opacity: 0.3; stroke: #2f6fd0; stroke-width: 1.6; }
/* The region an operation relates its subject to: neither the input nor the answer, so neither
   the dashed outline nor the solid fill. */
.gallery .probe { fill: #b2672a; fill-opacity: 0.16; stroke: #b2672a; stroke-width: 1.2;
  stroke-dasharray: 1 3; }
.gallery figcaption { font-size: 0.86em; line-height: 1.45; margin-top: 7px; }
.gallery figcaption .call { display: block; font-family: monospace; font-size: 0.95em;
  margin-bottom: 3px; }
.gallery figcaption .was { display: block; opacity: 0.65; margin-top: 3px; }
</style>"""

# The page around the figures, for the standalone file only. The book supplies its own.
SHELL = """<style>
:root { color-scheme: light dark;
  --ink: #1c1e22; --dim: #5d646d; --bg: #fbfaf8; --rule: #e0ddd7; --accent: #2f6fd0; }
@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) {
  --ink: #e7e5e0; --dim: #9ba1a9; --bg: #15171b; --rule: #31353c; --accent: #7aa9ea; } }
html { -webkit-text-size-adjust: 100%; }
body { margin: 0; background: var(--bg); color: var(--ink);
  font-family: Charter, "Iowan Old Style", "Source Serif 4", Georgia, Cambria, serif;
  font-size: 18px; line-height: 1.55; }
main { max-width: 1180px; margin: 0 auto; padding: 48px 16px 96px; }
h1 { font-size: 2.1rem; line-height: 1.15; margin: 0 0 18px; letter-spacing: -0.01em; }
h2 { font-size: 1.35rem; margin: 46px 0 10px; padding-bottom: 7px;
  border-bottom: 1px solid var(--rule); }
p { margin: 0 0 12px; max-width: 72ch; }
h1 + p { color: var(--dim); }
code { font-family: ui-monospace, "SF Mono", Menlo, Consolas, monospace; font-size: 0.88em; }
a { color: var(--accent); }
nav.jump { display: flex; flex-wrap: wrap; gap: 8px; margin: 22px 0 8px;
  padding: 14px 0; border-top: 1px solid var(--rule); border-bottom: 1px solid var(--rule); }
nav.jump a { text-decoration: none; font-size: 0.8rem; letter-spacing: 0.02em;
  padding: 5px 11px; border: 1px solid var(--rule); border-radius: 999px; color: var(--dim); }
nav.jump a:hover { color: var(--accent); border-color: var(--accent); }
footer { margin-top: 44px; padding-top: 16px; border-top: 1px solid var(--rule);
  color: var(--dim); font-size: 0.86rem; }
footer p { margin: 0; }
@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) .gallery .out {
  fill: #7aa9ea; stroke: #7aa9ea; } }
</style>"""

HEAD = """# Every operation, drawn

Each figure here was drawn by running the operation. The dashed outline is what went in, the solid
shape is what came back, and the line under it is what the same call measured. Nothing on this page
is a drawing of what an operation is believed to do.

Both engines are shown: the rectilinear one, whose edges run along the axes, and the octilinear
one, whose edges may also run at forty-five degrees. Every operation here is reachable from
[the command line](cli.md) where it has a subcommand, and from
[Python](python.md) and [C](c-api.md) for all of them. Coordinates are database units.

This page is generated by `scripts/gallery.py`, which `scripts/py-smoke.sh` runs with
`--check` inside `scripts/check.sh`. The gate fails if an operation has no figure, if a figure's
answer is its own input and so shows nothing, or if the page is out of date - and when it is out
of date it names the figures that were redrawn, which is what an engine change did to what this
page shows.
"""


def figure(c) -> str:
    """One figure, in the markup both pages carry.

    The book page and the standalone page emit this same string, so the two cannot disagree about
    what an operation did: there is one call to `svg` per figure, not one per page.
    """
    return ("<figure>"
            + svg(c["before"], c["shown"], c["call"], c.get("probe"))
            + '<figcaption><code class="call">' + html.escape(c["call"]) + "</code>"
            + html.escape(c["says"])
            + '<span class="was">' + c["result"].replace("`", "") + "</span>"
            + "</figcaption></figure>")


def build(groups) -> str:
    out = [HEAD, STYLE]
    for title, lede, cases in groups:
        out.append(f"\n## {title}\n\n{lede}\n")
        out.append('<div class="gallery">')
        out.extend(figure(c) for c in cases)
        out.append("</div>")
    return "\n".join(out) + "\n"


def anchor(title: str) -> str:
    """The fragment a heading gets, in the shape mdBook gives it, so a link holds on both pages."""
    return re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")


def paragraphs(md: str) -> list[str]:
    """The three Markdown constructs this page's prose uses, as HTML paragraphs.

    The prose is written once, in `HEAD` and in each group's lede. Converting it is less drift
    than a second copy of every sentence kept in HTML beside the first. A link to another page of
    the book does not resolve beside a single file, so its words are kept and the link dropped
    rather than a dead one offered.
    """
    out = []
    for para in re.split(r"\n\s*\n", md.strip()):
        text = html.escape(" ".join(para.split()))
        text = re.sub(r"`([^`]+)`", r"<code>\1</code>", text)
        text = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", text)
        text = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", text)
        out.append(f"<p>{text}</p>")
    return out


def standalone(groups) -> str:
    """The same figures as one file, with nothing beside it to fetch.

    Why a second page at all: the book page is Markdown with inline SVG, which a browser shows as
    source unless mdBook has rendered it and the site's stylesheets are reachable beside it. This
    one opens from the filesystem. It is written to `target/` and never committed, because a
    second committed copy of the figures is a second thing that can go stale.
    """
    title, lede = HEAD.split("\n", 1)
    title = title.lstrip("# ").strip()
    intro = paragraphs(lede)
    # The last paragraph says how the page is made and what the gate does with it. That is a note
    # about the page rather than about the engine, and above the figures it fills the first screen
    # with prose on a page whose answer is pictures. It goes underneath them.
    note = intro.pop()
    jump = "".join(f'<a href="#{anchor(t)}">{html.escape(t)}</a>' for t, _, _ in groups)
    body = [f"<h1>{html.escape(title)}</h1>", *intro, f'<nav class="jump">{jump}</nav>']
    for t, lede, cases in groups:
        body.append(f'<section id="{anchor(t)}">\n<h2>{html.escape(t)}</h2>')
        body.extend(paragraphs(lede))
        body.append('<div class="gallery">')
        body.extend(figure(c) for c in cases)
        body.append("</div>\n</section>")
    body.append(f"<footer>{note}</footer>")
    return ('<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8">\n'
            '<meta name="viewport" content="width=device-width, initial-scale=1">\n'
            f"<title>{html.escape(title)} - rectilis</title>\n{SHELL}\n{STYLE}\n</head>\n"
            "<body>\n<main>\n" + "\n".join(body) + "\n</main>\n</body>\n</html>\n")


def complaints(groups) -> list[str]:
    """What is wrong with the page beyond being out of date.

    Two things, and both are the work a person would otherwise have to remember. **Coverage**:
    the operations are read out of `crates/rectilis-py/src/lib.rs`, the same source
    `check-surface-parity.py` reads, so an operation added to the surface and not drawn fails
    here rather than being quietly absent. **Worth drawing**: a figure whose answer is its own
    input, or is empty, shows the reader nothing - a rule that found nothing looks exactly like a
    rule that does nothing - and three of the first twenty-eight were like that.
    """
    sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
    from surfaces import MODULE, python_surface

    source = (ROOT / "crates/rectilis-py/src/lib.rs").read_text()
    on_the_surface = {name for owner, name in python_surface(source)
                      if owner in ("PyRegion", "PyOctRegion") or
                      (owner == MODULE and name in ("merge", "boolean", "boolean_oct"))}
    drawn, out = set(), []
    for _, _, cases in groups:
        for c in cases:
            drawn.update(c["shows"])
            if c["before"] is None:
                continue
            if not c["shown"]:
                out.append(f"{c['call']} drew an empty answer: nothing to see")
            elif c["shown"] == c["before"] and not c["unchanged"]:
                out.append(f"{c['call']} answered with its own input, so the figure shows "
                           f"nothing: choose an input the operation does something to, or say "
                           f"in `unchanged` why this one is the point")
    for name in sorted(on_the_surface - drawn - set(NOT_DRAWN)):
        out.append(f"{name} is on the surface and no figure shows it: draw it, or say in "
                   f"NOT_DRAWN why a picture of it would say nothing")
    for name in sorted(set(NOT_DRAWN) - on_the_surface):
        out.append(f"NOT_DRAWN still lists {name}, which the surface no longer has")
    return out


FIGURE = re.compile(r'<figure>.*?<code class="call">(.*?)</code>(.*?)</figcaption></figure>', re.S)


def figures_of(page: str) -> dict[str, str]:
    """Each figure of a written page, by the call it draws. Two pages compare figure by figure."""
    return {m[1]: m[0] for m in ((m.group(0), m[1]) for m in FIGURE.finditer(page))}


def what_moved(old: str, new: str) -> list[str]:
    """Which figures a regeneration added, dropped or redrew.

    This is the question a reader of the page asks after the engine changes - what is different
    now - and nothing else in the repository answers it. A page written by hand cannot: it says
    what somebody last believed. This one is the engine's output, so comparing two of them says
    which operations behave differently, and the figure is the evidence rather than a note about
    it.
    """
    before, after = figures_of(old), figures_of(new)
    out = [f"new: {c}" for c in after if c not in before]
    out += [f"gone: {c}" for c in before if c not in after]
    out += [f"redrawn: {c}" for c in after if c in before and after[c] != before[c]]
    return sorted(out)


def signatures(owner: str) -> list[tuple[str, list[str], str]]:
    """Each method of one class: its name, the types it takes, and its first documented sentence.

    The docstrings are the Python reference and a test fails when one is missing, so a caption
    taken from here is written already and gated already; nobody writes it twice.
    """
    source = (ROOT / "crates/rectilis-py/src/lib.rs").read_text()
    i = source.index(f"#[pymethods]\nimpl {owner} {{")
    body = source[i:source.index("\n}\n", i)]
    out = []
    for m in re.finditer(r"((?:^\s*///.*\n)+)(?:\s*#\[[^\]]*\]\s*)*\s*fn (\w+)\(&self,?([^)]*)\)",
                         body, re.M):
        doc = " ".join(l.strip().lstrip("/").strip() for l in m[1].splitlines()).strip()
        kinds = [a.split(": ")[-1].strip() for a in m[3].split(",") if a.strip()]
        out.append((m[2], kinds, doc.split(". ")[0].rstrip(".") + "."))
    return out


# What to try when looking for an example by itself: shapes first, then values per argument type.
# A search over these is not cleverness, it is the two rules the check already has - the answer
# must not be empty and must not be the input - run over a handful of candidates instead of over
# one a person guessed.
STOCK: dict[str, object] = {
    "u64": [20, 50],
    "i64": [60],
    "f64": [90.0],
    "Box4": [(-20, -20, 170, 100)],
}


BINDINGS = {
    "box": "region(BOX)",
    "L": "region(EL)",
    "tailed block": "region(BLOCK, TAIL)",
    "two apart": "rectilis.merge([list(p) for p in TWO])",
    "ring": 'rectilis.boolean([list(RING[0])], [list(RING[1])], "not")',
}


def stock_shapes():
    return {
        "box": region(BOX),
        "L": region(EL),
        "tailed block": region(BLOCK, TAIL),
        "two apart": rectilis.merge([list(p) for p in TWO]),
        "ring": rectilis.boolean([list(RING[0])], [list(RING[1])], "not"),
    }


def propose(groups) -> int:
    """For every operation with no figure, find one and print the entry that would draw it.

    The judgement a person still has is whether the example is the *clearest* one, not whether it
    is a valid one; this gets a right figure onto the page without a conversation, and leaves
    improving it as an edit rather than as an act of authorship.
    """
    drawn = {s for _, _, cases in groups for c in cases for s in c["shows"]}
    missing = [(name, kinds, doc) for name, kinds, doc in signatures("PyRegion")
               if name not in drawn and name not in NOT_DRAWN and not name.startswith("__")]
    if not missing:
        print("every operation has a figure; nothing to propose")
        return 0
    other = region(RIGHT)
    for name, kinds, doc in missing:
        found = None
        for shape_name, r in stock_shapes().items():
            values = [[other] if k.endswith("PyRegion") else STOCK.get(k, []) for k in kinds]
            if any(not v for v in values):
                break
            for combo in itertools.product(*values):
                try:
                    answer = getattr(r, name)(*combo)
                except Exception:
                    continue
                if not hasattr(answer, "rings") or not answer.rings():
                    continue
                if answer.rings() != r.rings():
                    found = (shape_name, combo, answer)
                    break
            if found:
                break
        if not found:
            print(f"# {name}: no stock shape showed anything. Draw it by hand, or say in "
                  f"NOT_DRAWN why a picture of it would say nothing.")
            continue
        shape_name, combo, answer = found
        shown = ", ".join("other" if hasattr(v, "rings") else repr(v) for v in combo)
        print(f"""
    # Proposed: the {shape_name} is the first stock shape this operation does something to, and
    # the caption is the method's own docstring. Look at the figure before keeping it; a valid
    # example is not always the clearest one.
    subject = {BINDINGS[shape_name]}
    answer = subject.{name}({shown})
        case("region.{name}({shown})",
             "{doc}",
             rings_of(answer), measure(answer),
             rings_of(subject), shows="{name}"),""")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--check", action="store_true",
                    help="fail if docs/gallery.md is not what this produces")
    ap.add_argument("--standalone", nargs="?", metavar="PATH",
                    const=str(ROOT / "target" / "gallery.html"),
                    help="write one self-contained HTML file instead, openable from the "
                         "filesystem with no site around it (default target/gallery.html)")
    ap.add_argument("--propose", action="store_true",
                    help="find an example for every operation with no figure, and print the "
                         "entry that would draw it")
    args = ap.parse_args()
    groups = catalogue()
    if args.propose:
        return propose(groups)
    wrong = complaints(groups)
    for line in wrong:
        print(line, file=sys.stderr)
    if wrong:
        print("`python3 scripts/gallery.py --propose` finds an example for each and prints the "
              "entry that draws it.", file=sys.stderr)
        return 1
    page = build(groups)
    figures = page.count("<figure>")
    if args.standalone:
        doc = standalone(groups)
        drawn = doc.count("<figure>")
        # The two pages are built from one catalogue, so a disagreement here is a bug in this
        # file rather than something to report about the engine.
        if drawn != figures:
            print(f"the standalone page drew {drawn} figures where the book page drew "
                  f"{figures}", file=sys.stderr)
            return 1
        out = pathlib.Path(args.standalone)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(doc)
        print(f"{out} ({drawn} operations, one file, open it directly)")
        return 0
    if args.check:
        written = OUT.read_text() if OUT.exists() else ""
        if written != page:
            print(f"{OUT.relative_to(ROOT)} is not what scripts/gallery.py produces: "
                  f"run it and commit the result", file=sys.stderr)
            # Which figures, not just that the file differs: that is the answer to "what does
            # this change do", and the operations named here are the ones to look at.
            for line in what_moved(written, page):
                print(f"  {line}", file=sys.stderr)
            return 1
        print(f"the drawn reference is current ({figures} operations)")
        return 0
    OUT.write_text(page)
    print(f"{OUT.relative_to(ROOT)} ({figures} operations drawn by running them)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
