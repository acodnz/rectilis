#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Report an exact version pin that no crate uses, or that upstream has moved past.

Six dependencies are pinned with `=` in `[workspace.dependencies]`: the `egui` family, `wgpu`,
`lyon_tessellation` and `roxmltree`. They are pinned because `egui` releases break on a 0.x
boundary, the viewer's golden images are rendered by whatever version is in force, and
`egui_kittest` must agree with `eframe` on the `egui` it links. A pin is therefore a standing
decision, and a standing decision needs two things checked that nothing else checks.

**A pin no crate uses.** `[workspace.dependencies]` takes an entry whether or not any member says
`foo.workspace = true`, and an unused entry reads as a constraint while constraining nothing. This
is read off the manifests rather than from `cargo metadata`, which is the point: `cargo metadata`
resolves the graph, so a workspace entry nobody inherits is simply absent from it and the stale
line stays invisible. An unused pin is a defect in the repository and fails.

**A pin upstream has moved past.** This is not a defect: holding a version is often right. It is a
decision to revisit, which only the owner can make, so it ends with 75 - `check.sh`'s "blocked on
the owner", which is not a pass and is not a failure either. Clearing it means bumping the pin or
deciding the version holds; either way the decision is made rather than drifted into.

Without network access the first check still runs and the stage reports itself skipped, so this is
never a reason for the gate to fail offline.
"""
import json
import pathlib
import sys
import time
import tomllib
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
# The wheel and the fuzz targets are separate build graphs; they can inherit a workspace pin too.
MANIFESTS = sorted(ROOT.glob("crates/*/Cargo.toml")) + [ROOT / "fuzz/Cargo.toml"]
# crates.io asks for an identifying agent and no more than one request a second.
AGENT = "rectilis-check-pins (repository gate, scripts/check-pins.py)"
BLOCKED = 75
SKIPPED = 77


def load(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def pinned(table):
    """The `=X.Y.Z` entries of a dependency table, as `{name: version}`."""
    out = {}
    for name, spec in table.items():
        req = spec if isinstance(spec, str) else spec.get("version", "")
        if req.startswith("=") and not req[1:].startswith("="):
            out[name] = req[1:]
    return out


def dep_tables(manifest):
    """Every dependency table of one manifest, including per-target ones."""
    for key in ("dependencies", "dev-dependencies", "build-dependencies"):
        yield manifest.get(key, {})
    for cfg in manifest.get("target", {}).values():
        for key in ("dependencies", "dev-dependencies", "build-dependencies"):
            yield cfg.get(key, {})


def inherited(manifest):
    """The names this manifest takes from `[workspace.dependencies]`."""
    out = set()
    for table in dep_tables(manifest):
        for name, spec in table.items():
            if isinstance(spec, dict) and spec.get("workspace"):
                out.add(name)
    return out


def latest(name):
    """The newest version on crates.io that is neither yanked nor a pre-release."""
    url = f"https://crates.io/api/v1/crates/{name}"
    req = urllib.request.Request(url, headers={"User-Agent": AGENT})
    with urllib.request.urlopen(req, timeout=20) as r:
        body = json.load(r)
    best = None
    for v in body["versions"]:
        if v["yanked"] or "-" in v["num"]:
            continue
        key = parse(v["num"])
        if key is not None and (best is None or key > best[0]):
            best = (key, v["num"])
    return None if best is None else best[1]


def parse(num):
    try:
        return tuple(int(p) for p in num.split("."))
    except ValueError:
        return None


def main():
    root = load(ROOT / "Cargo.toml")
    pins = pinned(root.get("workspace", {}).get("dependencies", {}))
    used = set()
    direct = {}
    where = {}
    for path in MANIFESTS:
        if not path.exists():
            continue
        manifest = load(path)
        used |= inherited(manifest)
        for table in dep_tables(manifest):
            for name, version in pinned(table).items():
                direct[name] = version
                where.setdefault(name, []).append(str(path.relative_to(ROOT)))

    # Every pin to ask crates.io about: the workspace table plus any a crate pins on its own. A
    # crate that pins a name the workspace also pins is the crate's version that is built.
    everything = {**pins, **direct}
    for name, version in sorted(everything.items()):
        held = ", ".join(where.get(name, ["Cargo.toml"]))
        print(f"pinned in {held}: {name} ={version}")

    unused = sorted(name for name in pins if name not in used and name not in direct)
    for name in unused:
        print(f"UNUSED {name} ={pins[name]} is in [workspace.dependencies] and no crate inherits it")

    behind = []
    unreachable = []
    for i, (name, version) in enumerate(sorted(everything.items())):
        if i:
            # crates.io asks callers to leave a second between requests.
            time.sleep(1)
        try:
            newest = latest(name)
        except (urllib.error.URLError, TimeoutError, OSError, KeyError, ValueError) as e:
            unreachable.append(f"{name}: {e}")
            continue
        if newest is None:
            unreachable.append(f"{name}: crates.io listed no usable version")
        elif newest == version:
            print(f"current {name} ={version}")
        elif parse(newest) and parse(version) and parse(newest) < parse(version):
            print(f"ahead   {name} ={version}, crates.io newest is {newest}")
        else:
            behind.append((name, version, newest))
            print(f"BEHIND  {name} ={version}, crates.io has {newest}")

    if unused:
        print(f"an exact pin that no crate inherits: {', '.join(unused)}")
        return 1
    if unreachable:
        print(f"crates.io was not reachable for {len(unreachable)} of {len(everything)} pins: {unreachable[0]}")
        return SKIPPED
    if behind:
        names = ", ".join(f"{n} {v} -> {w}" for n, v, w in behind)
        print(f"a pin the owner must bump or hold: {names}")
        return BLOCKED
    return 0


if __name__ == "__main__":
    sys.exit(main())
