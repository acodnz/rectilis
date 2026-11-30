#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Writes crates/rectilis-viewer/fonts/rectilis-glyphs.ttf: the glyphs egui's widgets draw that its
bundled fonts lack, drawn here from straight lines so the font is ours and carries the
repository's licence. Today that is one glyph, U+1F4CB (clipboard), the label of the colour
picker's copy button.

Needs fontTools (`pip install fonttools`); the output is committed, so only a change to the
glyphs needs it run again.
"""
import os

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

UPM = 1000
OUT = os.path.join(os.path.dirname(__file__), "..", "crates", "rectilis-viewer", "fonts",
                   "rectilis-glyphs.ttf")


def rect(pen, x0, y0, x1, y1, hole=False):
    """A filled rectangle (clockwise), or a hole in one (anticlockwise)."""
    corners = [(x0, y0), (x0, y1), (x1, y1), (x1, y0)]
    if hole:
        corners.reverse()
    pen.moveTo(corners[0])
    for c in corners[1:]:
        pen.lineTo(c)
    pen.closePath()


def clipboard():
    pen = TTGlyphPen(None)
    rect(pen, 100, -60, 700, 700)               # the board
    rect(pen, 170, 10, 630, 630, hole=True)     # its face
    rect(pen, 280, 640, 520, 790)               # the clip
    for y0, x1 in ((450, 560), (330, 560), (210, 470)):
        rect(pen, 240, y0, x1, y0 + 50)         # lines of writing
    return pen.glyph()


def notdef():
    pen = TTGlyphPen(None)
    rect(pen, 50, 0, 450, 700)
    rect(pen, 100, 50, 400, 650, hole=True)
    return pen.glyph()


fb = FontBuilder(UPM, isTTF=True)
fb.setupGlyphOrder([".notdef", "clipboard"])
fb.setupCharacterMap({0x1F4CB: "clipboard"})
fb.setupGlyf({".notdef": notdef(), "clipboard": clipboard()})
fb.setupHorizontalMetrics({".notdef": (500, 50), "clipboard": (800, 100)})
fb.setupHorizontalHeader(ascent=800, descent=-200)
fb.setupNameTable({
    "familyName": "rectilis glyphs",
    "styleName": "Regular",
    "copyright": "Drawn for rectilis; MIT OR Apache-2.0",
    "licenseDescription": "MIT OR Apache-2.0",
})
fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
fb.setupPost()
fb.setupHead(created=0, modified=0)  # fixed times, so a re-run writes the same bytes
fb.save(OUT)
print(f"wrote {os.path.normpath(OUT)} ({os.path.getsize(OUT)} bytes)")
