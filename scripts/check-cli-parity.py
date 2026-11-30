#!/usr/bin/env python3
"""Every subcommand reaches the libraries, or a written reason says why not - and back again.

Principle 5 of `docs/ROADMAP.md` asks for every capability on all the surfaces: a CLI subcommand
with `--json` and a library call. Nothing held the command line to it. `rectilis stats`
reached the libraries on 2026-11-03, having been on the command line since the first commit, and
only because a person put the two lists side by side; the four commands that produce a file have
never reached them at all. Both facts are in the capability map's row for stats, clip, layer
filter, strict rewrite and headless PNG render. Neither was found by a check, because there was
none.

So this is the same mechanism `check-surface-parity.py` uses on Python against the C ABI, pointed
at the other seam. The surfaces share no names - a subcommand is `stats` where the call is
`Index.layer_totals` - so the comparison is a table of differences, and a difference missing from
it fails. The point is not the mapping. It is that a capability added to one surface and not the
others has to be written down as a decision instead of sitting there as a gap, which is exactly
how `stats` lasted as long as it did.

The table is read **both ways**, as that check's is. Forwards it says which subcommand is
answered by which call. Backwards the same entries say which library calls the command line can
reach, and what is left over is either covered by a rule about a whole class or named one item at
a time with the reason beside it. A library surface the command line is not is a legitimate
answer - a region lives in a caller's memory and no command line can be handed one - but it is
written here rather than assumed.

What this deliberately does not check:

- **The C ABI, directly.** `check-surface-parity.py` holds Python and C to each other in both
  directions already, so a capability on one of them is on both or is written down there. The
  comparison here is therefore the command line against Python, and C comes with it. What this
  check does read out of `crates/rectilis-capi/src/lib.rs` is the C names the table's prose claims,
  because a reason that names a call which no longer exists is a stale reason.
- **Options, and the shape of an answer.** The grain is the capability: a subcommand against a
  call. `check --space` against the `rules` argument of `Index.check`, or whether `info --json`
  and `Index.format` agree about the spelling of a format, is below it. That grain would need a
  third table of its own and is not attempted; `crates/rectilis-cli/tests/docs.rs` holds every
  option to being in `docs/cli.md`, which is the nearest thing to it.

Where the command line's surface is read from. `crates/rectilis-cli/tests/docs.rs` reads the help
the binary prints, which is right for that test: it holds a hand-written reference to what a user
is actually told. Here the `Commands:` block would cost a cargo build and a toolchain to learn ten
names that clap generates from one enum, so the enum is read instead - and read against the
`cmd/` modules beside it, so a subcommand arriving by some other route, or a module left behind
after one was dropped, fails. The enum and the printed help are tied together by that test, which
does have a binary to run.
"""

import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from surfaces import (
    MODULE,
    c_entry_points,
    python_class_names,
    python_surface,
)

ROOT = pathlib.Path(__file__).resolve().parent.parent


# A subcommand and what answers the same question in the libraries. The reason names the calls, in
# the spelling a caller types - `Index.layer_totals`, `Index(...)` for the constructor,
# `rectilis.compare` for a module function - and those names are read back out of it, so a reason
# that claims a call which does not exist fails as a stale entry. C calls named here are checked
# the same way, and a Rust path such as `rectilis_index::findings::compare` is prose rather than a
# claim.
#
# Read backwards, this is also the list of library calls the command line can reach, which is what
# the tables below are the rest of.
REACHES: dict[str, str] = {
    "index": (
        "Index(path) opens a layout and builds its index first when there is none or it is "
        "stale, which is the one `open_or_build` under both, and rectilis_index_open in C. What "
        "the subcommand adds to that is the report it prints"
    ),
    "info": (
        "Index.format, Index.cell_count and Index.meters_per_dbu, which in C are fields of the "
        "struct rectilis_index_info fills, with Index.path beside them. What a library caller does "
        "not get "
        "is the state of the index itself - whether one exists, whether it is fresh, and why not "
        "- and that is the one half of this subcommand which has no call to want: a caller "
        "holding an Index has already had it built"
    ),
    "stats": (
        "Index.cells, with Index.cell_info, Index.cell_name and Index.bbox per cell; "
        "Index.layer_counts for the records a cell holds and Index.layer_totals for what a top "
        "cell expands to; Index.layers; Index.top_cells; and Index.cell for --top. This is the "
        "capability that reached the libraries on 2026-11-03, after a week of being the command "
        "line's alone, and only because somebody put the two lists side by side - which is the "
        "failure this check exists to stop. Index.layer_names comes with it, and Index.layer_name "
        "is that same capability at the other grain: the subcommand prints every name with the "
        "layers it covers, where a library caller looks one name up. Index.property_count is "
        "the report's file.properties"
    ),
    "diff": (
        "Index.diff, which is rectilis_diff in C, and Index.top_cell for the top cell it compares "
        "when --top names none. Reading the comparison octilinearly is --octilinear here and a "
        "flag of Index.diff, where C has rectilis_diff_oct beside the plain call; which of those "
        "shapes is right is below the grain of this check"
    ),
    "check": (
        "Index.check, which is rectilis_check in C, and Index.top_cell for the top cell the "
        "subcommand checks when --top names none"
    ),
    "compare": (
        "rectilis.compare, which C hangs off a findings handle as rectilis_findings_compare. Both "
        "are clients of the same `rectilis_index::findings::compare`, which the command line was "
        "the only client of until 2026-11-03"
    ),
    "measure": (
        "Index.measure_at, which is rectilis_measure_at in C, both clients of the same "
        "`rectilis_index::pick::measure_at`, whose `measure_with` the viewer's `W` runs over its "
        "source; Index.top_cell for the top cell when --top names none"
    ),
    "view": (
        "Index.view, which is rectilis_view_of in C, makes the view the subcommand writes, "
        "with View.write for --out and View.to_json for the document it prints without one; "
        "Index.locate, rectilis_locate in C, answers --at, and --pick chooses among the places "
        "it lists; ViewList.add, rectilis_view_list_add in C, is --add. All of them are clients "
        "of the same `rectilis_index::view` and `rectilis_index::locate::go_to`. What the "
        "subcommand writes, `render --view` and `render --views` read, and View.read and "
        "ViewList.read are those readers: render keeps the drawing to itself, which is its own "
        "entry, and not the reading. The libraries reached none of this until 2026-11-25"
    ),
    "apply": (
        "rectilis.apply, which is rectilis_apply in C: the recipe in, the report out, both "
        "clients of `rectilis_index::layout_ops::apply`. The first calls that write a layout from "
        "the libraries, on 2026-11-28; the subcommand adds where indexes are kept and the run's "
        "time and memory to the report"
    ),
    "filter": (
        "rectilis.apply with one input read through a layer map that keeps the layers asked for "
        "and drops the rest, which is rectilis_apply in C. That recipe is what the subcommand "
        "runs, so the two are one path; it adds the layer names of --layer-map and the "
        "every-datatype form `1`, which a recipe spells out"
    ),
    "clip": (
        "rectilis.apply with a clip op, rectilis_apply in C, keeps the same geometry inside the "
        "box, which a test holds the two to. The subcommand's own walk, "
        "`rectilis_index::layout_ops::clip`, solves a repeated placement's copies inside the box "
        "as one grid where the recipe's writes them one by one, so the files differ in hierarchy "
        "and not in what they draw. Cutting a region in memory is not this capability: geometry "
        "cut in memory is a different thing from a clipped layout written out"
    ),
}


# A subcommand with nothing behind it in the libraries. Every entry says why, and a gap is allowed
# to be written down as a gap: the value of the row is that somebody decided it was one.
#
# Nothing is read out of these reasons. A reason here is free to name a call it is **not** reached
# by, and counting that as a mapping would say the opposite.
CLI_ONLY: dict[str, str] = {
    "rewrite": (
        "the work is in the engine, `rectilis_index::layout_ops::rewrite`, since 2026-11-28, and "
        "is not a library call yet. It streams the source file record by record, keeping what an "
        "index does not hold (the form of a path, every name table), where the one file-writing "
        "call the libraries have writes from the index; a second call that writes strict OASIS "
        "by another road is a decision of its own, not a line in this table"
    ),
    "render": (
        "it draws through a CPU rasteriser that is the command line's own, and nothing in the "
        "libraries returns an image. The capability map's row for headless PNG render calls it a "
        "gap rather than a design"
    ),
    "results": (
        "a gap, written down as one on 2026-11-28. Reading and writing another tool's results is "
        "`rectilis_index::results`, which the command line and the viewer are clients of, so "
        "nothing about the capability lives in the command line; what the libraries lack is a "
        "call over it. A script can already take what `results import` wrote, since the findings "
        "it writes are the file `rectilis compare` and `check --waivers` read; a library call "
        "that returns the run as findings, and the C handle beside it, is the next step and is "
        "not taken here"
    ),
    "replay": (
        "a session is a list of command lines, recorded by running the command line and replayed "
        "by running it again, so what it reproduces is the binary's own output; a library call "
        "has no arguments as typed, no exit code and no stdout to record, and a caller of the "
        "libraries who wants the same bytes again calls the same functions again"
    ),
}


# A whole class the command line does not carry, with the reason, and the number of its methods
# the reason was written against.
#
# The count is what keeps the blanket honest. Without it a new operation on a region would be
# waved through by a rule written years before it, and the question principle 5 asks about it -
# should this be on the command line too? - would never be put. With it, the class's surface
# changing fails, and the number is corrected by somebody who has looked.
#
# Both region classes are the same decision, written once.
A_REGION_IN_MEMORY = (
    "a region is a handle in the caller's memory, and a command line has nowhere to hold one: "
    "every one of these operations takes a region, and most return another, so a subcommand per "
    "operation would have to write its result to a file and read it back to compose two of them. "
    "The command line reaches the same engine where a whole question can be asked at once - "
    "`check` is these operations composed into a rule, `diff` into a comparison - and that is "
    "the shape it has. So this is a library surface the command line is not, and principle 5's "
    "every capability is read here as every capability a caller can ask for and not every step "
    "one is built from"
)

LIBRARY_ONLY_CLASSES: dict[str, tuple[int, str]] = {
    "PyRegion": (27, A_REGION_IN_MEMORY),
    "PyOctRegion": (22, A_REGION_IN_MEMORY),
    "PyShapes": (
        1,
        (
            "Shapes is what Index.shapes returns and nothing else makes one, so whether the "
            "command line should reach it is Index.shapes's entry below and not a second question"
        ),
    ),
}


# A view or a list held in a caller's memory: every entry below that names it is one decision.
A_DOCUMENT_IN_MEMORY = (
    "a view or a list held in a caller's memory, read a field at a time or built an entry at a "
    "time. The command line holds nothing between runs, so it reaches the same document as a "
    "file instead: `view` writes one, `view --add` builds a list an entry at a time on disk, and "
    "the document is JSON with a published schema that any tool reads. A subcommand per field "
    "would print one value of a file the caller already holds"
)

# One library call the command line cannot reach, by `(owner, name)` as `surfaces.python_surface`
# gives it. The value says why, and as above a gap written down as a gap is a legitimate entry.
LIBRARY_ONLY: dict[tuple[str, str], str] = {
    # --- A view document in memory.
    ("PyView", "from_json"): A_DOCUMENT_IN_MEMORY,
    ("PyView", "path"): A_DOCUMENT_IN_MEMORY,
    ("PyView", "content_hash"): A_DOCUMENT_IN_MEMORY,
    ("PyView", "cell"): A_DOCUMENT_IN_MEMORY,
    ("PyView", "window"): A_DOCUMENT_IN_MEMORY,
    ("PyViewList", "new"): A_DOCUMENT_IN_MEMORY,
    ("PyViewList", "from_json"): A_DOCUMENT_IN_MEMORY,
    ("PyViewList", "to_json"): A_DOCUMENT_IN_MEMORY,
    ("PyViewList", "write"): A_DOCUMENT_IN_MEMORY,
    ("PyViewList", "append"): A_DOCUMENT_IN_MEMORY,
    ("PyViewList", "entries"): A_DOCUMENT_IN_MEMORY,
    # --- Properties as a listing: the command line carries them where it writes a layout.
    ("PyIndex", "properties"): (
        "the command line carries every property where it writes a layout - filter and clip write "
        "them back, and count what a format has no place for - and stats counts them; a listing "
        "of every element's properties is a table for a script, which a library gives and a "
        "report does not"
    ),
    ("PyIndex", "file_properties"): (
        "as properties; info prints an OASIS file's own from the source, without an index"
    ),
    # --- A region comes back, so the reason the region classes are library-only covers these too.
    (MODULE, "merge"): "it returns a region, which is the entry for the region classes above",
    (MODULE, "boolean"): "it returns a region, as merge does",
    (MODULE, "boolean_oct"): "it returns a region, as merge does",
    ("PyIndex", "merged"): (
        "it returns a region: the merged layer the rules are measured on. `check` is what the "
        "command line does with one"
    ),
    # --- Decisions about reading geometry out as data.
    ("PyIndex", "polygons"): (
        "the command line writes geometry to a layout file, draws it, or reports what is wrong "
        "with it, and never prints the shapes themselves. Principle 4 says what that would have "
        "to be - a table with a published schema, Arrow or Parquet for a result this size - and "
        "the roadmap puts results as Arrow in H2. A subcommand that prints polygons as JSON "
        "before then would be the text-first shape principle 4 refuses"
    ),
    ("PyIndex", "shapes"): (
        "as polygons, which it is the streaming form of: it holds one square of the region at a "
        "time instead of the whole answer, which is a difference in what a caller's memory does "
        "and not a capability a subcommand could have"
    ),
    # --- Gaps, recorded as gaps. Neither is a decision; both are small and both were found by
    # this check on 2026-11-06, which is what it is for.
    ("PyIndex", "labels"): (
        "a gap rather than a design. No subcommand reports a label: `stats` and `info` report "
        "the layer *names* a file declares, which is a different record, and nothing prints the "
        "text placed in a cell with where it sits. It is on the same axis as `stats` before "
        "2026-11-03, the other way round"
    ),
    ("PyIndex", "cell_rows"): (
        "a gap rather than a design, found when the cell list was added on 2026-11-28: the "
        "viewer's cells panel shows it and the libraries return it, and no subcommand prints it. "
        "`stats` reports what a top holds per layer and not per cell"
    ),
    ("PyIndex", "user_units_per_dbu"): (
        "a gap rather than a design, and a line of `info` wide. `info` reports meters_per_dbu "
        "and not the user units a file declares beside it, although the index carries both and "
        "the file-producing commands write the ratio through to their output"
    ),
}


def kebab(variant: str) -> str:
    """A clap subcommand's name, as it renames an enum variant."""
    return re.sub(r"(?<!^)(?=[A-Z])", "-", variant).lower()


def subcommands(args_rs: str) -> list[str]:
    """The subcommands, from the one `Subcommand` enum the command line has."""
    block = re.search(
        r"^#\[derive\([^\n]*\bSubcommand\b[^\n]*\)\]\npub enum Command \{(.*?)^\}",
        args_rs,
        re.M | re.S,
    )
    if block is None:
        raise SystemExit("could not find `pub enum Command` in crates/rectilis-cli/src/args.rs")
    return [kebab(v) for v in re.findall(r"^    ([A-Z][A-Za-z0-9]*)\(", block.group(1), re.M)]


def claimed(reason: str, classes: dict[str, str]) -> set[tuple[str, str]]:
    """The library calls a reason names, as `(owner, name)` pairs."""
    out: set[tuple[str, str]] = set()
    for published, struct in classes.items():
        out.update(
            (struct, method)
            for method in re.findall(rf"\b{published}\.([a-z_0-9]+)", reason)
        )
        # The constructor is spelled as the call it is: `Index(path)`, never `Index.new`.
        if re.search(rf"\b{published}\(", reason):
            out.add((struct, "new"))
    out.update((MODULE, fn) for fn in re.findall(rf"\b{MODULE}\.([a-z_0-9]+)", reason))
    return out


def main() -> int:
    args_rs = (ROOT / "crates/rectilis-cli/src/args.rs").read_text()
    pysrc = (ROOT / "crates/rectilis-py/src/lib.rs").read_text()
    capi = (ROOT / "crates/rectilis-capi/src/lib.rs").read_text()

    missing: list[str] = []
    stale: list[str] = []

    commands = subcommands(args_rs)
    # The second witness: one module per subcommand, so a command that did not come from the enum,
    # or a module outliving the command it served, is not silent.
    modules = {
        path.stem.replace("_", "-")
        for path in (ROOT / "crates/rectilis-cli/src/cmd").glob("*.rs")
        if path.stem != "mod"
    }
    for name in sorted(modules - set(commands)):
        stale.append(f"crates/rectilis-cli/src/cmd/{name}.rs serves no subcommand of `Command`")
    for name in sorted(set(commands) - modules):
        stale.append(f"the subcommand {name} has no module in crates/rectilis-cli/src/cmd")

    classes = python_class_names(pysrc)
    surface = python_surface(pysrc)
    entry_points = c_entry_points(capi)

    # Forwards: a subcommand is answered somewhere in the libraries, or is written down as the
    # command line's own.
    reached: set[tuple[str, str]] = set()
    for command in commands:
        in_reaches, in_cli_only = command in REACHES, command in CLI_ONLY
        if in_reaches and in_cli_only:
            stale.append(
                f"{command} is in both REACHES and CLI_ONLY, which cannot both be true"
            )
            continue
        if in_cli_only:
            continue
        if not in_reaches:
            missing.append(
                f"the subcommand `rectilis {command}` is in neither table: name the library calls "
                f"it reaches in REACHES, or say in CLI_ONLY why the command line keeps it alone"
            )
            continue
        calls = claimed(REACHES[command], classes)
        if not calls:
            stale.append(
                f"the REACHES entry for {command} names no library call, so it claims a reach it "
                f"does not show"
            )
        reached.update(calls)
    for table, label in ((REACHES, "REACHES"), (CLI_ONLY, "CLI_ONLY")):
        for command in sorted(set(table) - set(commands)):
            stale.append(f"{label} lists {command}, which is not a subcommand")

    # A call claimed in a reason has to exist, in either language.
    for owner, name in sorted(reached - set(surface)):
        where = f"{MODULE}.{name}" if owner == MODULE else f"{owner}.{name}"
        stale.append(f"REACHES names the library call {where}, which Python no longer has")
    named_in_prose: set[str] = set()
    for reason in (*REACHES.values(), *CLI_ONLY.values(), *LIBRARY_ONLY.values()):
        named_in_prose.update(re.findall(r"\brectilis_[a-z_0-9]+\b(?!::)", reason))
    for name in sorted(named_in_prose - entry_points):
        stale.append(f"the C call {name}, named in a reason, is not an entry point")

    # Backwards: the same entries say what the command line can reach, and everything else is
    # covered by a class rule or named one item at a time.
    for owner, name in surface:
        where = f"{MODULE}.{name}" if owner == MODULE else f"{owner}.{name}"
        if (owner, name) in reached:
            if (owner, name) in LIBRARY_ONLY:
                stale.append(
                    f"LIBRARY_ONLY lists {where}, which REACHES says a subcommand reaches"
                )
            continue
        if owner in LIBRARY_ONLY_CLASSES or (owner, name) in LIBRARY_ONLY:
            continue
        missing.append(
            f"the library call {where} is reached from no subcommand: add the subcommand, or say "
            f"in LIBRARY_ONLY why the command line needs none"
        )

    owners = {owner for owner, _ in surface}
    for cls, (count, _) in sorted(LIBRARY_ONLY_CLASSES.items()):
        if cls not in owners:
            stale.append(f"LIBRARY_ONLY_CLASSES lists {cls}, which Python no longer has")
            continue
        found = sum(1 for owner, _ in surface if owner == cls)
        if found != count:
            stale.append(
                f"LIBRARY_ONLY_CLASSES says {cls} has {count} methods and it has {found}: say "
                f"whether the command line should carry the difference, then correct the number"
            )
    for owner, name in sorted(LIBRARY_ONLY):
        where = f"{MODULE}.{name}" if owner == MODULE else f"{owner}.{name}"
        if (owner, name) not in set(surface):
            stale.append(f"LIBRARY_ONLY lists {where}, which Python no longer has")
        elif owner in LIBRARY_ONLY_CLASSES:
            stale.append(
                f"LIBRARY_ONLY lists {where}, which the rule about {owner} already covers"
            )

    for line in missing:
        print(line, file=sys.stderr)
    for line in stale:
        print(f"the table is stale: {line}", file=sys.stderr)
    if missing or stale:
        return 1
    print(
        f"every rectilis subcommand reaches the libraries or says why not "
        f"({len(commands)} of them, {len(CLI_ONLY)} the command line's alone), and every Python "
        f"method and function is reached from the command line or accounted for "
        f"({len(surface)} of them, {len(LIBRARY_ONLY_CLASSES)} classes and "
        f"{len(LIBRARY_ONLY)} single calls)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
