# SPDX-License-Identifier: MIT OR Apache-2.0
"""Puts pictures side by side with a plain label under each, on the README's dark ground.

    python3 sheet.py OUT.png COLS PNG "title" "note" [PNG "title" "note" ...]

Under the README's pictures the titles are prose, so the command line sets them in a plain face.

This is the only thing done to a picture after the engine drew it: it is placed, and a line or
two of text is set under it. Nothing is drawn over it, and it is not scaled. A `.webp` is written
lossless, for a picture whose PNG is too big for a README.
"""
import sys

from PIL import Image, ImageDraw, ImageFont

BG = (0x0d, 0x11, 0x17)    # GitHub's dark page, as the hero uses
TEXT = (0xc9, 0xd1, 0xd9)
DIM = (0x8b, 0x94, 0x9e)
PAD = 18


def _first(names, size):
    for name in names:
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            continue
    return ImageFont.load_default(size)


def font(size):
    return _first(("DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                   "Arial.ttf", "/System/Library/Fonts/Helvetica.ttc"), size)


def mono(size):
    return _first(("DejaVuSansMono.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                   "/System/Library/Fonts/Menlo.ttc"), size)


def compose(out, cols, panels, code=False):
    """`panels` is a list of (image, title, note), the note set under the title in grey. With
    `code` the titles are set in a fixed-width face, for a title that is a line of code."""
    pw = max(p[0].width for p in panels)
    ph = max(p[0].height for p in panels)
    cap = 104
    rows = (len(panels) + cols - 1) // cols
    sheet = Image.new("RGB", (cols * pw + (cols + 1) * PAD, rows * (ph + cap) + PAD), BG)
    draw = ImageDraw.Draw(sheet)
    f_title, f_note = (mono(30) if code else font(30)), font(28)
    for i, (img, title, note) in enumerate(panels):
        x = PAD + (i % cols) * (pw + PAD)
        y = PAD + (i // cols) * (ph + cap)
        sheet.paste(img.convert("RGB"), (x, y))
        draw.text((x, y + ph + 12), title, font=f_title, fill=TEXT)
        if note:
            draw.text((x, y + ph + 48), note, font=f_note, fill=DIM)
    if str(out).endswith(".webp"):
        # Lossless: the pixels are the engine's, only packed tighter than a PNG packs them.
        sheet.save(out, "WEBP", lossless=True, method=6)
    else:
        sheet.save(out, optimize=True)


if __name__ == "__main__":
    out, cols, rest = sys.argv[1], int(sys.argv[2]), sys.argv[3:]
    if len(rest) % 3:
        sys.exit(__doc__)
    compose(out, cols, [(Image.open(rest[i]), rest[i + 1], rest[i + 2])
                        for i in range(0, len(rest), 3)])
