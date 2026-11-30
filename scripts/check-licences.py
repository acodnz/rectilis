#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Fail if anything we build has no licence, or none outside GPL, LGPL, AGPL and SSPL.

It walks the dependency graph that `cargo metadata` resolves from **every workspace member**, and
then again from the wheel, which is a separate build graph outside the workspace. Each crate's SPDX
licence expression is read: `A OR B` needs one permissible side, `A AND B` needs both, and `WITH`
exceptions are ignored. Apache-2.0-only crates (winit) and `image` are fine. A `LicenseRef-*` term
counts as not permissive, which is what excluded Slint.

It used to walk from `rectilis-viewer` alone, on the reasoning that the viewer has by far the largest
graph. That is true and it is not the same as covering what we ship: seven crates reached by other
members were never checked, and a dependency added to the C ABI or to the wheel would have been
checked by nothing at all. The viewer's 432 became 439 for the workspace, plus 41 for the wheel.

**A tool that makes an artefact is not a dependency of it, and that distinction is deliberate here
rather than an oversight.** `cbindgen`, which generates the C header, is MPL-2.0 and is invoked as a
program by `scripts/gen-capi-header.sh`; it is in no crate's dependency graph, so this check never
sees it, and nothing it is licensed under reaches a published artefact. The same would hold for a
generator run once whose output is committed. What this check is about is what we **link and ship**.
If a tool ever becomes a build dependency - a `build.rs` that calls a library rather than a script
that calls a binary - it enters the graph and is judged like everything else, which is the right
outcome and the reason the distinction is written down instead of assumed.

`cargo metadata` resolves every platform, so a crate that only a wasm or a Windows build reaches is
checked too. What this does not report is **which target brings a crate in**, and that is the
difference between "stop shipping this" and "it never reaches the native build". A finding here is
a reason to look, not yet a reason to act.
"""
import json
import os
import re
import subprocess
import sys

# The wheel is a `cdylib` for Python and is excluded from the workspace, so `cargo metadata` at
# the root does not see it. It is published, so it is checked.
OUTSIDE = ("crates/rectilis-py/Cargo.toml",)
COPYLEFT = re.compile(r"^(A?L?GPL|SSPL)(-|$)", re.IGNORECASE)


def term_ok(term):
    if term.startswith("LicenseRef-") or term.startswith("DocumentRef-"):
        return False
    return COPYLEFT.match(term) is None


def tokens(expr):
    return re.findall(r"\(|\)|[^\s()]+", expr.replace("/", " OR "))


def parse_or(toks):
    ok = parse_and(toks)
    while toks and toks[0].upper() == "OR":
        toks.pop(0)
        right = parse_and(toks)
        ok = ok or right
    return ok


def parse_and(toks):
    ok = parse_atom(toks)
    while toks and toks[0].upper() == "AND":
        toks.pop(0)
        right = parse_atom(toks)
        ok = ok and right
    return ok


def parse_atom(toks):
    if not toks:
        raise ValueError("unexpected end of expression")
    t = toks.pop(0)
    if t == "(":
        ok = parse_or(toks)
        if not toks or toks.pop(0) != ")":
            raise ValueError("missing )")
        return ok
    if t.upper() in ("OR", "AND", "WITH", ")"):
        raise ValueError("unexpected " + t)
    if toks and toks[0].upper() == "WITH":
        toks.pop(0)
        if not toks:
            raise ValueError("WITH needs an exception")
        toks.pop(0)
    return term_ok(t.rstrip("+")) if t.endswith("+") else term_ok(t)


def permissive(expr):
    toks = tokens(expr)
    ok = parse_or(toks)
    if toks:
        raise ValueError("trailing " + toks[0])
    return ok


def graph(cargo, manifest):
    """Every crate reachable from the workspace members of one manifest, with their packages."""
    cmd = [cargo, "metadata", "--locked", "--format-version", "1"]
    if manifest:
        cmd += ["--manifest-path", manifest]
    out = subprocess.run(cmd, capture_output=True, text=True)
    if out.returncode != 0:
        print(out.stderr, file=sys.stderr)
        return None, None
    meta = json.loads(out.stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    # Every member is a root, so a dependency of any crate we build is reached. Keying on one
    # package name is how seven crates went unchecked.
    roots = list(meta["workspace_members"])
    seen, todo = set(roots), list(roots)
    while todo:
        cur = todo.pop()
        for dep in nodes[cur]["deps"]:
            kinds = {k["kind"] for k in dep["dep_kinds"]}
            # A dependency's own dev-dependencies are not built for us.
            if cur not in roots and kinds <= {"dev"}:
                continue
            if dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    return seen, packages


def main():
    cargo = os.environ.get("CARGO_BIN") or os.environ.get("CARGO") or "cargo"
    seen, packages = graph(cargo, None)
    if seen is None:
        return 2
    counts = [("workspace", len(seen))]
    for manifest in OUTSIDE:
        more, theirs = graph(cargo, manifest)
        if more is None:
            return 2
        counts.append((manifest, len(more)))
        # Two graphs resolve separately, so one crate can appear under two ids. A licence belongs
        # to the package, so a union by id is right and the total is of distinct ids.
        packages = {**theirs, **packages}
        seen = seen | more
    bad = []
    for pid in sorted(seen, key=lambda i: packages[i]["name"]):
        p = packages[pid]
        expr = p.get("license")
        if not expr:
            bad.append("%s %s: no licence" % (p["name"], p["version"]))
            continue
        try:
            ok = permissive(expr)
        except ValueError as e:
            bad.append("%s %s: cannot read licence %r (%s)" % (p["name"], p["version"], expr, e))
            continue
        if not ok:
            bad.append("%s %s: %s has no permissive option" % (p["name"], p["version"], expr))
    if bad:
        print("licence check failed:")
        for b in bad:
            print("  " + b)
        return 1
    where = ", ".join("%s %d" % (name, n) for name, n in counts)
    print("licence check: %d crates, all permissive (%s)" % (len(seen), where))
    return 0


if __name__ == "__main__":
    sys.exit(main())
