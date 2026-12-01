# SPDX-License-Identifier: MIT OR Apache-2.0
"""Draws what `gates.py` computed: run it, take its regions, and draw their rings.

    python3 draw_gates.py OUT.png

Run from the folder that holds the layout `gates.py` opens, with the extension importable.
`gates.py` is run as it stands, by `runpy`, so the code the README shows beside the picture is
the code that made it. Every shape drawn here is a ring the engine returned; nothing is drawn
from a belief about what an operation does. The input layers are filled in the colours
`rectilis render` gives them, at its 60 % alpha, and each answer is drawn solid over its inputs
in outline.
"""
import pathlib
import runpy
import sys

from PIL import Image, ImageDraw

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from sheet import BG, compose  # noqa: E402

ns = runpy.run_path(str(HERE / "gates.py"), run_name="__main__")
x1, y1, x2, y2 = ns["window"]

DIM = (0x8b, 0x94, 0x9e)
# The palette `rectilis render` reports for layers 1, 2 and 3 in its legend.
LAYER = {"diff": (0xe6, 0x19, 0x4b), "poly": (0x3c, 0xb4, 0x4b), "contact": (0x43, 0x63, 0xd8)}
ANSWER = (0x58, 0xa6, 0xff)

PW = 900                       # one panel, in pixels
K = PW / (x2 - x1)
PH = round((y2 - y1) * K)
SCALE = 2                      # drawn at twice the size and reduced, for smooth edges


def to_px(p):
    # A layout counts up and a picture counts down.
    return ((p[0] - x1) * K * SCALE, (y2 - p[1]) * K * SCALE)


def layer_of(region, fill=None, outline=None, width=1):
    img = Image.new("RGBA", (PW * SCALE, PH * SCALE), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    for ring in region.rings():
        pts = [to_px(p) for p in ring]
        if fill is not None:
            d.polygon(pts, fill=fill)
        if outline is not None:
            d.line(pts + pts[:1], fill=outline, width=width * SCALE, joint="curve")
    return img


def panel(answer):
    img = Image.new("RGBA", (PW * SCALE, PH * SCALE), BG + (255,))
    if answer is None:
        for name in ("diff", "poly", "contact"):
            img = Image.alpha_composite(img, layer_of(ns[name], fill=LAYER[name] + (153,)))
    else:
        for name in ("diff", "poly", "contact"):
            img = Image.alpha_composite(img, layer_of(ns[name], outline=DIM + (150,)))
        img = Image.alpha_composite(img, layer_of(ns[answer], fill=ANSWER + (170,),
                                                  outline=ANSWER + (255,), width=2))
    return img.resize((PW, PH), Image.LANCZOS)


def note(name):
    r = ns[name]
    return f"{len(r.components())} pieces, {r.area:,} nm²"


compose(sys.argv[1], 2, [
    (panel(None), "diff, poly, contact", "the three layers as read from the file"),
    (panel("gate"), "gate = poly.intersected(diff)", note("gate")),
    (panel("source_drain"), "source_drain = diff.without(poly)", note("source_drain")),
    (panel("floating"), "floating = source_drain.not_interacting(contact)", note("floating")),
], code=True)
