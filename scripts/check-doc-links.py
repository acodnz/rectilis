#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Every relative link in the built documentation site reaches something.

A link between two documents is written once and read as long as the document lives, and the
thing it reaches can be renamed by someone who never opens the page that points at it. In a
checkout the forge resolves these links; in the site they are resolved by the directory this
checks, which also carries files that are not pages - the licences, a fixture manifest - and
turns each `README.md` into an `index.html`. So this is where a link that stopped working shows.

A link with a fragment is held to the fragment too, because a heading is renamed as easily as a
file and a link to a heading that is gone lands the reader at the top of the page with no sign
that anything was missed.

The generated API reference is not checked: rustdoc writes its own links and holds itself to
them, and there are hundreds of thousands of them.

    scripts/check-doc-links.py SITE_DIR
"""

import re
import sys
from pathlib import Path
from urllib.parse import unquote

# mdBook's own pages, which link to chapters that may legitimately not exist (the 404 page) or
# collect every chapter at once (the print page).
NOT_A_PAGE = {"404.html", "print.html", "toc.html"}

LINK = re.compile(r'(?:href|src)="([^"]+)"')
ANCHOR = re.compile(r'(?:id|name)="([^"]+)"')


def anchors(path: Path) -> set[str]:
    """Every fragment that page offers."""
    return set(ANCHOR.findall(path.read_text(errors="replace")))


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    site = Path(sys.argv[1])
    broken: list[str] = []
    pages = 0
    known: dict[Path, set[str]] = {}
    for page in sorted(site.rglob("*.html")):
        relative = page.relative_to(site).as_posix()
        if relative.startswith("api/") or relative in NOT_A_PAGE:
            continue
        pages += 1
        for link in LINK.findall(page.read_text(errors="replace")):
            if "://" in link or link.startswith(("/", "mailto:", "data:")):
                continue
            path, _, fragment = link.partition("#")
            target = (page.parent / unquote(path)) if path else page
            if path and not target.exists():
                broken.append(f"{relative} links to {link}, which is not in the site")
                continue
            if not fragment or target.suffix != ".html":
                continue
            if target not in known:
                known[target] = anchors(target)
            if unquote(fragment) not in known[target]:
                broken.append(f"{relative} links to {link}, and that page has no such anchor")
    for problem in broken:
        print(problem, file=sys.stderr)
    if broken:
        return 1
    print(f"{pages} pages, every relative link and anchor reaching something")
    return 0


if __name__ == "__main__":
    sys.exit(main())
