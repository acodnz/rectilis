#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Renames the product everywhere, from `brand.toml`.

    python3 scripts/rename-brand.py NEW_NAME NEW_INDEX_TAG [--dry-run] [--allow-dirty]

NEW_NAME is lowercase ASCII letters; NEW_INDEX_TAG is three of them. The tag names the index
file: the extension becomes `<tag>idx` and the magic `<TAG>IDX`, keeping the writer version
digits that follow it.

What it does, in order:

 1. renames the crate directories under `crates/`,
 2. renames every tracked file whose name holds the old word,
 3. renames the committed index seeds to the new extension,
 4. replaces the word, in all three cases, in every tracked text file,
 5. rewrites `brand.toml`,
 6. regenerates the glyph font and the committed index seeds, and runs `cargo fmt`.

Step 6 needs `fontTools` and a Rust toolchain. If either is missing the script says which command
to run by hand rather than leaving a half-renamed tree; nothing in steps 1 to 5 depends on them.

The working tree must be clean, so that `git diff` afterwards is the rename and nothing else.
`docs/adr/0005-the-product-name-is-one-command.md` says which layers are literal by construction.
"""
from __future__ import annotations

import argparse
import pathlib
import re
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
BRAND = ROOT / "brand.toml"
WORD = re.compile(r"^[a-z]+$")


def run(*args: str, check: bool = True) -> str:
    out = subprocess.run(args, cwd=ROOT, capture_output=True, text=True)
    if check and out.returncode != 0:
        sys.exit(f"{' '.join(args)} failed:\n{out.stderr}")
    return out.stdout


def read_brand() -> tuple[str, str]:
    text = BRAND.read_text(encoding="utf-8")
    name = re.search(r'(?m)^name = "([a-z]+)"$', text)
    tag = re.search(r'(?m)^index-tag = "([a-z]{3})"$', text)
    if not name or not tag:
        sys.exit(f"{BRAND.name} has no `name` or `index-tag` line to read")
    return name.group(1), tag.group(1)


def rules(old_name: str, old_tag: str, new_name: str, new_tag: str) -> list[tuple[str, str]]:
    # The tag pair goes first: the old tag can be a prefix of the old name, and `<tag>idx` must
    # not be rewritten by the name rule on its way past.
    return [
        (f"{old_tag.upper()}IDX", f"{new_tag.upper()}IDX"),
        (f"{old_tag}idx", f"{new_tag}idx"),
        (old_name.upper(), new_name.upper()),
        (old_name.capitalize(), new_name.capitalize()),
        (old_name, new_name),
    ]


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("new_name")
    p.add_argument("new_index_tag")
    p.add_argument("--dry-run", action="store_true", help="say what would change, write nothing")
    p.add_argument("--allow-dirty", action="store_true", help="do not require a clean working tree")
    a = p.parse_args()

    new_name, new_tag = a.new_name.lower(), a.new_index_tag.lower()
    if not WORD.fullmatch(new_name):
        sys.exit("NEW_NAME must be lowercase ASCII letters only")
    if not WORD.fullmatch(new_tag) or len(new_tag) != 3:
        sys.exit("NEW_INDEX_TAG must be exactly three lowercase ASCII letters")

    old_name, old_tag = read_brand()
    if (new_name, new_tag) == (old_name, old_tag):
        sys.exit(f"the name is already {old_name} and the index tag {old_tag}; nothing to do")
    if not a.allow_dirty and not a.dry_run and run("git", "status", "--porcelain").strip():
        sys.exit("the working tree is not clean; commit or stash first, or pass --allow-dirty")

    subs = rules(old_name, old_tag, new_name, new_tag)
    print(f"{old_name} -> {new_name}, index {old_tag}idx -> {new_tag}idx")

    # ---- 1 to 3: paths. Longest first, so a nested path is not renamed out from under its parent.
    tracked = run("git", "ls-files").splitlines()
    moves: list[tuple[str, str]] = []
    for d in sorted((ROOT / "crates").glob(f"{old_name}-*"), key=lambda q: -len(str(q))):
        moves.append((f"crates/{d.name}", f"crates/{d.name.replace(old_name, new_name, 1)}"))
    for f in tracked:
        base = pathlib.PurePosixPath(f).name
        new_base = base
        if f".{old_tag}idx" in base:
            new_base = new_base.replace(f".{old_tag}idx", f".{new_tag}idx")
        if old_name in new_base:
            new_base = new_base.replace(old_name, new_name)
        if new_base != base:
            parent = str(pathlib.PurePosixPath(f).parent)
            src = f
            for a_, b_ in moves:  # the file may already have moved with its crate directory
                if src.startswith(a_ + "/"):
                    src = b_ + src[len(a_):]
                    parent = str(pathlib.PurePosixPath(src).parent)
                    break
            moves.append((src, f"{parent}/{new_base}"))

    for src, dst in moves:
        print(f"  move {src} -> {dst}")
        if not a.dry_run:
            run("git", "mv", src, dst)

    # ---- 4: text. `git grep -I` is git's own text/binary split, so no binary is ever rewritten.
    files = run("git", "grep", "-I", "-l", "-i", "-e", old_name, "-e", f"{old_tag}idx", check=False)
    changed, tally = 0, {}
    for f in files.splitlines():
        q = ROOT / f
        if q.is_symlink():
            print(f"  skip symlink {f}")
            continue
        before = q.read_text(encoding="utf-8")
        after = before
        for a_, b_ in subs:
            n = after.count(a_)
            if n:
                tally[a_] = tally.get(a_, 0) + n
                after = after.replace(a_, b_)
        if after != before:
            changed += 1
            if not a.dry_run:
                q.write_text(after, encoding="utf-8")
    print(f"  {changed} text files, " + ", ".join(f"{k} x{v}" for k, v in sorted(tally.items())))

    # ---- 5: brand.toml. Its own prose was rewritten by step 4; the two values are set here.
    if not a.dry_run:
        text = BRAND.read_text(encoding="utf-8")
        text = re.sub(r'(?m)^name = ".*"$', f'name = "{new_name}"', text)
        text = re.sub(r'(?m)^index-tag = ".*"$', f'index-tag = "{new_tag}"', text)
        BRAND.write_text(text, encoding="utf-8")

    if a.dry_run:
        print("\ndry run: nothing was written")
        return

    # ---- 6: the generated files that carry the name in their bytes.
    left = []
    if shutil.which("python3") and subprocess.run(
        [sys.executable, "-c", "import fontTools"], capture_output=True
    ).returncode == 0:
        print(run(sys.executable, "scripts/make-glyph-font.py").strip())
    else:
        left.append("pip install fonttools && python3 scripts/make-glyph-font.py")
    if shutil.which("cargo"):
        run("bash", "scripts/regen-index-seeds.sh")
        run("cargo", "fmt", "--all")
        print("  glyph font and index seeds regenerated, cargo fmt run")
    else:
        left += ["bash scripts/regen-index-seeds.sh", "cargo fmt --all"]

    print(f"\nrenamed. `git status` is the change; run `scripts/check.sh` before committing.")
    if left:
        print("still to run by hand (the name is in these files' bytes, not their text):")
        for c in left:
            print(f"  {c}")


if __name__ == "__main__":
    main()
