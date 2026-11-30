#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Every documented target of the workspace has a reference of its own.

rustdoc writes one directory per target, named after the target with `-` turned into `_`, and two
targets that share a name share that directory: the one documented last overwrites the other's
index page and leaves its item pages orphaned beside it. Nothing in the build says so - both
targets document cleanly, and a reader simply cannot reach one of them.

So this reads the workspace's own target list and fails on a collision, naming the two targets.
With a directory of built documentation given, it also checks that each target has one.

    scripts/check-api-docs.py [DIR]
"""

import json
import subprocess
import sys
from pathlib import Path

# A target kind that rustdoc writes a directory for. A `test`, `bench` or `example` target is not
# documented, and `custom-build` is the build script.
DOCUMENTED = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro", "bin"}


def targets() -> dict[str, list[str]]:
    """Doc directory -> the targets that want to write it, as `<package> <kind> <name>`."""
    out = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        capture_output=True,
        text=True,
        check=True,
    )
    wanted: dict[str, list[str]] = {}
    for package in json.loads(out.stdout)["packages"]:
        for target in package["targets"]:
            kinds = set(target["kind"]) & DOCUMENTED
            if not kinds or not target.get("doc", True):
                continue
            kind = "lib" if kinds - {"bin"} else "bin"
            key = target["name"].replace("-", "_")
            wanted.setdefault(key, []).append(
                f"{package['name']} {kind} `{target['name']}`"
            )
    return wanted


def main() -> int:
    wanted = targets()
    problems = []
    for directory, claimants in sorted(wanted.items()):
        if len(claimants) > 1:
            problems.append(
                f"{directory}/ is written by {len(claimants)} targets, so all but one are "
                f"unreachable: " + ", ".join(sorted(claimants))
            )
    if len(sys.argv) > 1:
        built = Path(sys.argv[1])
        for directory in sorted(wanted):
            if not (built / directory / "index.html").is_file():
                problems.append(f"{built / directory / 'index.html'} was not built")
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        return 1
    print(f"{len(wanted)} documented targets, each with a reference of its own")
    return 0


if __name__ == "__main__":
    sys.exit(main())
