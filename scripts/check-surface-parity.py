#!/usr/bin/env python3
"""Every Python method and function has a C call behind it, or a written reason why not.

Three gaps were found on 2026-11-02 by comparing the surfaces by hand rather than reading either
of them: a region's connected pieces, three operations the C++ class was missing, and a file whose
top cells C could not list at all. Each had been reachable from Python the whole time. The C and
C++ headers check each other by name, because the wrapper calls the function; Python and C do not
share names, so the comparison here is a table of the differences, and a difference that is not in
it fails.

The point of the table is not the mapping. It is that a method added to one surface and not the
other has to be written down as a decision instead of sitting there as a gap.

The module's own functions - `rectilis.merge`, `rectilis.boolean` - are part of that surface and were
not compared until 2026-11-03, which is a gap in the check rather than in either surface: all
three of them did reach C. They are listed under the module's name, so a function added beside
them is held to the same rule as a method.

The comparison runs **both ways** from 2026-11-03. Until then a C entry point with nothing behind
it in Python passed in silence, which is the direction new work actually arrives from: the C ABI
got the connected pieces, the top cells and the run-to-run comparison first, and Python followed
only because a person remembered. The other way needs no second table - an entry below names the C
call it goes to, so reading the same table backwards says which C entry points are accounted for -
plus the families of calls a Python caller never has (freeing, counting, stepping, reading an
error) as one rule each, and the handful of single calls whose answer Python hands over some other
way.

What reads the two surfaces out of their source moved to `surfaces.py` on 2026-11-06, when
`check-cli-parity.py` came to need the same reading of Python. The patterns there are the ones
this check grew, comments and all; the tables below are still this check's own.
"""

import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from surfaces import MODULE, c_entry_points, python_surface

ROOT = pathlib.Path(__file__).resolve().parent.parent

# A Python method whose C call is named differently, or which C does not need. Every entry says
# which, because the second kind is a decision and the first is only spelling.
ELSEWHERE = {
    # --- Spelling: the same capability under the name each language's callers expect.
    ("PyIndex", "new"): "rectilis_index_open",
    ("PyIndex", "cell"): "rectilis_cell_by_name",
    ("PyIndex", "merged"): "rectilis_merged_layer",
    ("PyIndex", "polygons"): "rectilis_query_polygons",
    ("PyIndex", "view"): "rectilis_view_of",
    ("PyViewList", "entries"): (
        "rectilis_view_list_at with rectilis_view_list_name, rectilis_view_list_note and "
        "rectilis_view_list_count"
    ),
    ("PyRegion", "rects"): "rectilis_region_rect with rectilis_region_rect_count",
    ("PyOctRegion", "trapezoids"): (
        "rectilis_oct_region_trapezoid with rectilis_oct_region_trapezoid_count"
    ),
    # --- Spelling: fields of the struct rectilis_index_info writes, not calls of their own.
    ("PyIndex", "cell_count"): "rectilis_index_info.cell_count",
    ("PyIndex", "format"): "rectilis_index_info.format",
    ("PyIndex", "meters_per_dbu"): "rectilis_index_info.meters_per_dbu",
    ("PyIndex", "user_units_per_dbu"): "rectilis_index_info.user_units_per_dbu",
    # --- Spelling: the module's own functions, where C hangs one off a handle.
    (MODULE, "compare"): (
        "rectilis_findings_compare: Python takes two lists of findings, where a C caller holds two "
        "findings handles and the call belongs on them"
    ),
    # --- Decisions: C has no such call, and these say why it needs none.
    ("PyIndex", "path"): "in C the path is the caller's own argument",
    ("PyIndex", "shapes"): (
        "Python holds a query's answer in a list, so reading a die needs the region cut into "
        "squares; rectilis_query_polygons hands each polygon to a callback and holds nothing"
    ),
    ("PyShapes", "steps"): "as shapes: in C there is nothing to step through",
    ("PyOctRegion", "perimeter_approximately"): (
        "an octilinear boundary is a + b * sqrt(2) and the pair is exact; C returns the pair and "
        "leaves the one number to the caller, which docs/c-api.md says in those words"
    ),
    # turned, mirrored and scaled are one C call, rectilis_region_transformed, taking a turn, a
    # mirror and a magnification together. Their reach is the same: a right-angle turn and a
    # mirror keep a region's size and a magnification is a whole number of one or more, so no
    # combination the single call accepts is refused a step at a time. Checked 2026-11-02 against
    # the engine, which refuses forty-five degrees on either region type however it is asked.
    ("PyRegion", "turned"): "rectilis_region_transformed",
    ("PyRegion", "mirrored"): "rectilis_region_transformed",
    ("PyRegion", "scaled"): "rectilis_region_transformed",
    ("PyOctRegion", "turned"): "rectilis_oct_region_transformed",
    ("PyOctRegion", "mirrored"): "rectilis_oct_region_transformed",
    ("PyOctRegion", "scaled"): "rectilis_oct_region_transformed",
}


# A whole family of C calls a Python caller never reaches for: the name it matches, a second call
# that has to exist beside it, and the reason Python needs none. A rule that matches no entry
# point fails as a stale entry does: it is either wrong or left over.
#
# The second call is what keeps the two accessor rules honest. `_at` and `_count` are the shape of
# stepping through a handle, and on their own they would excuse any call ending that way - a new
# capability named `rectilis_density_at` would be waved through with no Python behind it. So `_at`
# is only the accessor of something that is also counted, and a count is only of something that
# has another call of its own. `{stem}` is what the rule's own group matched.
FAMILIES = [
    (r"_free$", None, "C hands ownership back and Python's collector does that"),
    (
        r"^rectilis_index_close$",
        None,
        "closing is what dropping the object does in Python",
    ),
    (
        r"^rectilis_error_",
        None,
        "a failure is an exception in Python, with its message in the exception",
    ),
    (
        r"(?P<stem>.+)_count$",
        r"^{stem}($|_)",
        "Python returns a list, and a list carries its own length",
    ),
    (
        r"(?P<stem>.+)_at$",
        r"^{stem}_count$",
        "Python returns the whole list, where C hands out one element at a time",
    ),
]

# A single C call whose answer a Python caller gets some other way. The value says which way,
# because that is the decision; a C call missing from here and from everything above is a gap.
NO_PYTHON_CALL = {
    "rectilis_diff_oct": "Index.diff(octilinear=True): one call with a flag, not two calls",
    "rectilis_finding_rule": "a key of a row in the list Index.check returns",
    "rectilis_finding_rings": "a key of a row in the list Index.check returns",
    "rectilis_finding_area": "a key of a row in the list Index.check returns",
    "rectilis_finding_perimeter": "a key of a row in the list Index.check returns",
    "rectilis_finding_bbox": "a key of a row in the list Index.check returns",
    "rectilis_findings_summary": (
        "the keys Index.check returns beside `findings`: `box` for the area walked, `clean` and "
        "`stopped` as they are, the two counts as the lengths of the lists, and `regions` and "
        "`fused` per rule in `rules` rather than summed over them, which is the sum and the rows "
        "it came from"
    ),
    "rectilis_place_info": "a key of a row in the list rectilis.compare returns",
    "rectilis_place_rule": "a key of a row in the list rectilis.compare returns",
    "rectilis_place_before": "a key of a row in the list rectilis.compare returns",
    "rectilis_place_after": "a key of a row in the list rectilis.compare returns",
    "rectilis_version": "the module attribute rectilis.__version__, which is not a call",
    "rectilis_located_truncated": "the key `truncated` of the dict Index.locate returns",
    "rectilis_located_name": (
        "the key `cell` or `text` of a place in the dict Index.locate returns"
    ),
}


# The prefixes a type's calls carry, longest first, so a method matches a call of the same name
# once the type's prefix is off it: `area` on a region finds `rectilis_region_area` and
# `area_eighths` finds the octilinear one.
PREFIXES = (
    "rectilis_view_list_",
    "rectilis_view_",
    "rectilis_oct_region_",
    "rectilis_region_",
    "rectilis_oct_",
    "rectilis_cell_",
    "rectilis_",
)


def bases_of(name: str) -> set[str]:
    """The names a Python method could carry for this C call: itself, and itself stripped."""
    return {name} | {
        name[len(prefix) :] for prefix in PREFIXES if name.startswith(prefix)
    }


def main() -> int:
    capi = (ROOT / "crates/rectilis-capi/src/lib.rs").read_text()
    pysrc = (ROOT / "crates/rectilis-py/src/lib.rs").read_text()

    entry_points = c_entry_points(capi)
    # The names are pooled rather than kept per type, which is loose in one direction: a method
    # on one class passes on a call belonging to another. That costs a wrong match and never a
    # missed gap, and the alternative - a prefix per class written here - is a second table to
    # keep right.
    bases = {base for name in entry_points for base in bases_of(name)}

    missing: list[str] = []
    stale: list[str] = []
    seen: set[tuple[str, str]] = set()
    # The same names again without their class, for reading the comparison the other way.
    reached: set[str] = set()
    for owner, name in python_surface(pysrc):
        seen.add((owner, name))
        reached.add(name)
        if name not in bases and (owner, name) not in ELSEWHERE:
            missing.append(f"{owner}.{name}")

    for key in sorted(ELSEWHERE):
        if key not in seen:
            stale.append(
                f"ELSEWHERE lists {key[0]}.{key[1]}, which Python no longer has"
            )

    # The same table backwards. A C entry point is accounted for when a Python name reaches it by
    # the pooled match above, when an entry of ELSEWHERE names it, when one of FAMILIES covers it,
    # or when NO_PYTHON_CALL says how Python gets that answer instead. Reading the values for C
    # names is loose in the same direction as the pooled match: a call mentioned in passing in
    # another entry's reason counts as accounted for. A person wrote the name there, which is the
    # whole point of the table, and the cost is a wrong match rather than a missed gap.
    named_in_table: set[str] = set()
    for reason in ELSEWHERE.values():
        named_in_table.update(re.findall(r"rectilis_[a-z_0-9]+", reason))
    # `rectilis_index_info.cell_count` names a field of the struct the call writes, so the name read
    # out of it is the call before the dot. A name here that is not an entry point is a renamed or
    # removed call the table still claims.
    for name in sorted(named_in_table - entry_points):
        stale.append(f"the C call {name}, named in ELSEWHERE")

    unmatched: list[str] = []
    families = [(re.compile(pattern), beside) for pattern, beside, _ in FAMILIES]
    used: set[int] = set()
    for name in sorted(entry_points):
        hit = None
        for i, (rule, beside) in enumerate(families):
            found = rule.search(name)
            if not found:
                continue
            if beside is not None:
                stem = re.escape(found.group("stem"))
                wanted = re.compile(beside.format(stem=stem))
                if not any(
                    wanted.search(other) for other in entry_points if other != name
                ):
                    continue
            hit = i
            used.add(i)
            break
        if bases_of(name) & reached:
            continue
        if name in named_in_table or hit is not None or name in NO_PYTHON_CALL:
            continue
        unmatched.append(name)
    for i, (pattern, _, _) in enumerate(FAMILIES):
        if i not in used:
            stale.append(f"the family {pattern!r}, which covers no C entry point")
    for name in sorted(NO_PYTHON_CALL):
        if name not in entry_points:
            stale.append(
                f"NO_PYTHON_CALL still lists {name}, which is not a C entry point"
            )

    for name in missing:
        print(
            f"{name} has no C call and no entry in ELSEWHERE: add the call, or say there why C "
            f"does not need one",
            file=sys.stderr,
        )
    for name in unmatched:
        print(
            f"the C call {name} is reached from nothing in Python: add the method or function, or "
            f"say in NO_PYTHON_CALL how a Python caller gets that answer instead",
            file=sys.stderr,
        )
    for name in stale:
        print(f"the table is stale: {name}", file=sys.stderr)
    if missing or stale or unmatched:
        return 1
    print(
        f"every Python method and function reaches the C ABI "
        f"({len(seen)} of them, {len(ELSEWHERE)} named elsewhere), and every C entry point is "
        f"reached from Python or accounted for ({len(entry_points)} of them, "
        f"{len(FAMILIES)} families and {len(NO_PYTHON_CALL)} single calls)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
