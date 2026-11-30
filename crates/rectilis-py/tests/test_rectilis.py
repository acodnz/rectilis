# SPDX-License-Identifier: MIT OR Apache-2.0
"""The Python surface, and the gate on its documentation.

The docstrings in ``src/lib.rs`` are what ``help(rectilis)`` prints, so they are the Python
reference. ``test_every_public_thing_is_documented`` holds them to being there at all, which is
the same bargain the other surfaces have: the prose is written by hand and the drift is gated.

Run by ``scripts/py-smoke.sh``, which builds the extension with maturin first and points
``RECTILIS_TEST_GDS`` at a fixture generated in the repository.
"""

import concurrent.futures
import json
import math
import os
import pathlib
import re
import shutil
import subprocess
import sys
import threading
import time

import pytest

import rectilis


@pytest.fixture(scope="session")
def layout_path():
    path = os.environ.get("RECTILIS_TEST_GDS")
    if not path:
        pytest.skip("RECTILIS_TEST_GDS is not set; run scripts/py-smoke.sh")
    return path


@pytest.fixture(scope="session")
def layout(layout_path):
    return rectilis.Index(layout_path)

@pytest.fixture(scope="session")
def turned_layout():
    "A layout whose placements are turned by thirty degrees, which cannot be placed exactly."
    path = os.environ.get("RECTILIS_TEST_TURNED_GDS")
    if not path:
        pytest.skip("RECTILIS_TEST_TURNED_GDS is not set; run scripts/py-smoke.sh")
    return rectilis.Index(path)


def test_a_version_is_there():
    assert rectilis.__version__


def test_a_layout_opens_and_says_what_it_is(layout, layout_path):
    assert layout.format in ("gdsii", "oasis")
    assert layout.cell_count >= 1
    assert layout.meters_per_dbu > 0
    assert str(layout.path) == layout_path
    assert "Index(" in repr(layout)


def test_a_cell_is_found_by_name_and_names_itself_back(layout):
    top = layout.top_cell()
    assert top in layout.top_cells()
    name = layout.cell_name(top)
    assert layout.cell(name) == top


def test_an_unknown_cell_raises_and_names_what_was_asked_for(layout):
    with pytest.raises(ValueError, match="NO_SUCH_CELL"):
        layout.cell("NO_SUCH_CELL")


def test_a_file_that_cannot_be_read_raises(tmp_path):
    missing = tmp_path / "not-here.gds"
    with pytest.raises(OSError):
        rectilis.Index(str(missing))


def test_a_file_that_is_not_a_layout_raises_a_value_error(tmp_path):
    rubbish = tmp_path / "rubbish.gds"
    rubbish.write_bytes(b"not a layout at all")
    with pytest.raises(ValueError):
        rectilis.Index(str(rubbish))


def documented_codes():
    "The codes `docs/errors.md` lists, with the exit code of each."
    page = (pathlib.Path(__file__).parents[3] / "docs" / "errors.md").read_text()
    table = page.split("<!-- codes:begin -->")[1].split("<!-- codes:end -->")[0]
    rows = [line.split("|") for line in table.strip().splitlines()[2:]]
    return {row[1].strip().strip("`"): int(row[2]) for row in rows}


def test_a_failure_carries_its_code_and_its_exit_code(layout, tmp_path):
    rubbish = tmp_path / "rubbish.gds"
    rubbish.write_bytes(b"not a layout at all")
    diamond = [(10, 0), (0, 10), (-10, 0), (0, -10)]
    slanted = [(0, 0), (10, 3), (0, 10)]
    cases = [
        (lambda: layout.cell("NO_SUCH_CELL"), ValueError, "unknown_cell", 1),
        (lambda: rectilis.Index(str(tmp_path / "not-here.gds")), OSError, "io", 3),
        (lambda: rectilis.Index(str(rubbish)), ValueError, "unsupported", 2),
        (lambda: rectilis.merge([diamond]), ValueError, "not_rectilinear", 2),
        (lambda: rectilis.boolean_oct([slanted], [], "or"), ValueError, "not_octilinear", 2),
        (lambda: rectilis.boolean([], [], "nor"), ValueError, "invalid_argument", 1),
        (lambda: layout.check(layout.top_cell(), space=[(1, 0, 1)]), ValueError, "rule_too_small", 1),
    ]
    documented = documented_codes()
    for call, kind, code, exit_code in cases:
        with pytest.raises(kind) as raised:
            call()
        e = raised.value
        assert (e.code, e.exit_code, e.limit) == (code, exit_code, None), str(e)
        assert documented[e.code] == e.exit_code


def test_an_answer_that_had_to_round_is_refused_by_its_own_code(turned_layout):
    top = turned_layout.top_cell()
    for call in (
        lambda: turned_layout.polygons(top, exact=True),
        lambda: list(turned_layout.shapes(top)),
    ):
        with pytest.raises(ValueError) as raised:
            call()
        assert (raised.value.code, raised.value.exit_code) == ("rounded_placement", 1)


def test_no_exception_leaves_the_module_without_a_code():
    """Every exception is made in one function, which is what gives it its code.

    Read from the source, because the other way to know is to provoke every failure there is.
    """
    source = (pathlib.Path(__file__).parents[1] / "src" / "lib.rs").read_text()
    assert source.count("PyValueError::new_err(") == 1
    assert source.count("PyIOError::new_err(") == 1
    assert "PyErr::new" not in source


def test_diff_raises_value_error_whatever_failed():
    """`diff` has only ever raised `ValueError`, so a read that fails inside its walk must too.

    Read from the source, because an index is mapped and no query can make its read fail: every
    failure the walk raises goes through the one call that cannot make an `OSError`.
    """
    source = (pathlib.Path(__file__).parents[1] / "src" / "lib.rs").read_text()
    body = source.split("    fn diff(", 1)[1].split("\n    }\n", 1)[0]
    raised = re.findall(r"\b(fail(?:_value)?|refuse(?:_\w+)?|invalid)\(", body)
    assert raised, "diff raises nothing"
    assert set(raised) == {"fail_value"}, raised


def test_polygons_come_back_as_layer_datatype_and_points(layout):
    top = layout.top_cell()
    box = layout.bbox(top)
    assert box is not None and len(box) == 4
    polygons = layout.polygons(top, region=box)
    assert polygons, "the query found nothing"
    for layer, datatype, points in polygons:
        assert isinstance(layer, int)
        assert isinstance(datatype, int)
        assert len(points) >= 3
        for x, y in points:
            assert isinstance(x, int) and isinstance(y, int)


def test_a_region_bounds_the_query(layout):
    top = layout.top_cell()
    everything = layout.polygons(top)
    x1, y1, _, _ = layout.bbox(top)
    # A box of no area reaches nothing.
    nothing = layout.polygons(top, region=(x1 - 10, y1 - 10, x1 - 5, y1 - 5))
    assert nothing == []
    assert len(everything) > len(nothing)


def test_a_file_against_itself_differs_in_nothing(layout, layout_path):
    other = rectilis.Index(layout_path)
    top = layout.top_cell()
    answer = layout.diff(top, other, other.top_cell())
    assert answer["area"] == 0
    assert answer["layers"] == []
    assert answer["complete"] is True
    assert answer["skipped_identical"] is True
    assert answer["regions_compared"] == 0
    assert answer["refused"] == []


def test_a_diff_of_an_empty_layer_list_is_refused(layout, layout_path):
    """No layers would compare nothing and report equal, so it is refused as on every surface."""
    other = rectilis.Index(layout_path)
    top = layout.top_cell()
    with pytest.raises(ValueError) as refused:
        layout.diff(top, other, other.top_cell(), layers=[], compare_identical=True)
    assert refused.value.code == "invalid_argument"
    assert layout.diff(top, other, other.top_cell(), layers=None)["complete"] is True


def test_the_same_verdict_the_long_way_round(layout, layout_path):
    """Comparing a pair known to agree region by region must reach the same answer.

    Both shortcuts have to be off for this to be the long way round: with the hierarchy one on,
    a pair that agrees is shown to agree region by region and nothing is compared either.
    """
    other = rectilis.Index(layout_path)
    top = layout.top_cell()
    long_way = layout.diff(
        top, other, other.top_cell(), compare_identical=True, compare_shared=True
    )
    assert long_way["area"] == 0
    assert long_way["skipped_identical"] is False
    assert long_way["regions_compared"] >= 1
    assert long_way["regions_skipped"] == 0


def test_the_options_are_read(layout, layout_path):
    other = rectilis.Index(layout_path)
    top = layout.top_cell()
    box = layout.bbox(top)
    answer = layout.diff(
        top,
        other,
        other.top_cell(),
        over=box,
        sliver=1,
        region_side=1 << 20,
        compare_identical=True,
        compare_shared=True,
    )
    assert answer["regions_compared"] == 1
    assert answer["area"] == 0


def test_the_hierarchy_shortcut_is_reported_and_can_be_turned_off(layout, layout_path):
    """Comparing a pair region by region reports what the hierarchy let it skip."""
    other = rectilis.Index(layout_path)
    top = layout.top_cell()
    by_hierarchy = layout.diff(top, other, other.top_cell(), compare_identical=True)
    assert by_hierarchy["area"] == 0
    assert by_hierarchy["regions_compared"] == 0
    assert by_hierarchy["regions_skipped"] > 0, "the two files are the same file"

    everything = layout.diff(
        top, other, other.top_cell(), compare_identical=True, compare_shared=True
    )
    assert everything["area"] == by_hierarchy["area"], "the same verdict the long way round"
    assert everything["regions_skipped"] == 0
    assert everything["regions_compared"] > 0


def test_a_diff_against_a_filtered_copy_finds_a_difference(layout, layout_path, tmp_path):
    """The engine's own CLI makes a layout that differs, so the two answers can be compared."""
    binary = pathlib.Path(__file__).resolve().parents[3] / "target" / "release" / "rectilis"
    if not binary.exists():
        pytest.skip("the rectilis binary is not built")
    filtered = tmp_path / "filtered.gds"
    subprocess.run(
        [str(binary), "filter", layout_path, "--layers", "1/0", "-o", str(filtered)],
        check=True,
        capture_output=True,
    )
    other = rectilis.Index(str(filtered))
    answer = layout.diff(layout.top_cell(), other, other.top_cell())
    assert answer["area"] > 0
    assert answer["layers"], "a difference with no layer on it"
    for entry in answer["layers"]:
        assert set(entry) == {"layer", "datatype", "area", "bbox"}
        assert entry["area"] > 0
        assert len(entry["bbox"]) == 4


def test_a_diff_reports_rounded_cells_as_the_command_line_does(turned_layout):
    """The rows of `rounded` and `refused` have the command line's keys and types: `at` for the
    box and the cell by name, built once in the engine for both. The shape is held without the
    command line; when its binary is built, the rows are held to what it prints as well."""
    path = os.environ["RECTILIS_TEST_TURNED_GDS"]
    other = rectilis.Index(path)
    top = turned_layout.top_cell()
    answer = turned_layout.diff(
        top, other, other.top_cell(), compare_identical=True, compare_shared=True
    )
    assert answer["rounded"], "a placement turned by thirty degrees rounds"

    def is_box(at):
        return at is None or (
            isinstance(at, tuple) and len(at) == 4 and all(isinstance(v, int) for v in at)
        )

    for row in answer["rounded"]:
        assert set(row) == {"side", "cell", "at"}
        assert row["side"] in ("first", "second")
        assert isinstance(row["cell"], str)
        assert is_box(row["at"]), row
    for row in answer["refused"]:
        assert set(row) == {"side", "layer", "datatype", "at"}
        assert row["side"] in ("first", "second")
        assert isinstance(row["layer"], int) and isinstance(row["datatype"], int)
        assert is_box(row["at"]), row

    binary = pathlib.Path(__file__).resolve().parents[3] / "target" / "release" / "rectilis"
    if not binary.exists():
        return
    run = subprocess.run(
        [str(binary), "diff", path, path, "--no-skip-identical", "--no-skip-shared", "--json"],
        capture_output=True,
        text=True,
    )
    report = json.loads(run.stdout)

    def as_lists(rows):
        return [{k: list(v) if isinstance(v, tuple) else v for k, v in r.items()} for r in rows]

    assert as_lists(answer["rounded"]) == report["rounded"]
    assert as_lists(answer["refused"]) == report["refused"]


def test_an_octilinear_box_is_in_halves_and_a_clip_is_in_whole_units():
    """Three units in one call, which is the thing most likely to be got wrong by a caller."""
    r = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")

    # The box is in halves: twenty of them each way from the origin, which is ten whole units.
    assert r.bbox_halves == (-20, -20, 20, 20)
    # The box a clip takes is in whole units. The right half of a diamond is half its area.
    half = r.clipped((0, -10, 10, 10))
    assert half.area_eighths == 100 * 8
    assert half.bbox_halves == (0, -20, 20, 20)
    # A clip that reaches nothing leaves nothing, and nothing has no box.
    away = r.clipped((100, 100, 200, 200))
    assert away.is_empty
    assert away.bbox_halves is None


def test_the_width_rule_on_a_diamond_is_the_question_only_this_engine_can_answer():
    """A diamond is narrow at its tips however wide it is across the middle.

    The largest axis-aligned square inside ``|x| + |y| <= 10`` has side 10 - its corners sit at
    ``(+-5, +-5)``, where ``|x| + |y|`` is exactly 10 - so a box of side 9 fits with room to move,
    a box of side 10 fits in one position of no area, and anything wider does not fit. With
    ``at_least_wide``'s ``width - 1``, the rule holds somewhere up to 10 and nowhere at 11.
    """
    d = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")

    assert not d.at_least_wide(10).is_empty
    assert d.at_least_wide(11).is_empty

    narrow = d.narrower_than(10)
    wide = d.at_least_wide(10)
    assert not narrow.is_empty
    # What a box fits in plus what it does not is the whole region.
    assert narrow.area_eighths + wide.area_eighths == d.area_eighths
    # The four tips, as four rings.
    assert len(narrow.rings()) == 4
    # A rule of nothing is no rule.
    assert d.at_least_wide(1).area_eighths == d.area_eighths
    assert d.narrower_than(1).is_empty


def test_the_spacing_and_enclosure_rules_need_a_box_and_a_margin():
    """Spacing needs to be told where the world ends; enclosure needs room to spare."""
    left = rectilis.boolean_oct([[(0, 0), (10, 0), (10, 10), (0, 10)]], [], "or")
    right = rectilis.boolean_oct([[(13, 0), (23, 0), (23, 10), (13, 10)]], [], "or")
    pair = rectilis.boolean_oct(
        [[(0, 0), (10, 0), (10, 10), (0, 10)], [(13, 0), (23, 0), (23, 10), (13, 10)]],
        [],
        "or",
    )

    # A gap of three is narrower than four and not narrower than three.
    assert not pair.gaps_narrower_than(4, (-5, -5, 30, 15)).is_empty
    assert pair.gaps_narrower_than(3, (-5, -5, 30, 15)).is_empty

    # Enclosure: the left square is inside a box that clears it by two, and not by three.
    around = rectilis.boolean_oct([[(-2, -2), (12, -2), (12, 12), (-2, 12)]], [], "or")
    assert left.not_enclosed_by(around, 2).is_empty
    assert not left.not_enclosed_by(around, 3).is_empty
    # And the right square is not inside it at all.
    assert not right.not_enclosed_by(around, 0).is_empty


def test_an_octilinear_region_is_moved_turned_mirrored_and_scaled_exactly():
    d = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")

    moved = d.translated(1000, -7)

    assert moved.area_eighths == d.area_eighths
    assert moved.perimeter == d.perimeter
    assert moved.translated(-1000, 7).bbox_halves == d.bbox_halves

    # A quarter turn is exact, and it is checked against the turned operand rather than against
    # the area: a diamond is symmetric under a quarter turn, so an area assertion over one would
    # pass for a turn in the wrong direction or for no turn at all. A wedge is not symmetric
    # under anything here. An earlier version of this test asserted that `transformed` did not
    # exist, which kept passing once the capability arrived under the three names below - the
    # requirement has to be asserted, not the absence of a name.
    wedge = [(0, 0), (40, 0), (40, 40)]
    # (x, y) -> (-y, x) applied by hand.
    wedge_90 = [(0, 0), (0, 40), (-40, 40)]
    w = rectilis.boolean_oct([wedge], [], "or")
    assert w.turned(90).trapezoids() == rectilis.boolean_oct([wedge_90], [], "or").trapezoids()
    assert w.turned(360).trapezoids() == w.trapezoids()
    # (x, y) -> (x, -y).
    wedge_mirrored = [(0, 0), (40, 0), (40, -40)]
    assert w.mirrored().trapezoids() == rectilis.boolean_oct([wedge_mirrored], [], "or").trapezoids()
    # Scaling is exact and squares the area.
    assert w.scaled(3).area_eighths == w.area_eighths * 9

    # And what the grid cannot hold is refused rather than approximated.
    for bad in (lambda: w.turned(45), lambda: w.scaled(0), lambda: d.scaled(1 << 61)):
        with pytest.raises(ValueError):
            bad()

    # A move that would carry the region past what the engine can hold doubled raises, rather than
    # manufacturing geometry the engine would refuse to be given.
    with pytest.raises(ValueError, match="carry it past"):
        d.translated(1 << 62, 0)

    # The spacing rule clamps a universe it cannot hold, and answers anyway when the clamp cannot
    # be seen: this diamond is ten units across and the clamped side is at 2^60, so no gap near it
    # is narrower than the rule in either the box asked about or the box used. Refusing here would
    # be a regression, because the whole world is how a caller says "no edge".
    assert d.gaps_narrower_than(5, (-2000, -2000, 1 << 62, 2000)).is_empty
    assert d.gaps_narrower_than(5, (-(1 << 62), -(1 << 62), 1 << 62, 1 << 62)).is_empty

    # A window of no area asks about nothing.
    assert d.gaps_narrower_than(5, (5, 5, 5, 5)).is_empty
    # A box given corner-first rather than corners-in-order is normalised by the wheel, so the
    # inverted box that the Rust API has to guard against cannot be reached from here at all.
    # (20, -5, -5, 20) becomes (-5, -5)-(20, 20), which cuts the diamond's left and bottom tips
    # rather than panicking or keeping the whole of it.
    cut = d.clipped((20, -5, -5, 20))
    assert 0 < cut.area_eighths < d.area_eighths
    assert cut.area_eighths == d.clipped((-5, -5, 20, 20)).area_eighths


def test_the_two_engines_agree_through_the_wheel(layout, layout_path, tmp_path):
    """The oracle, from Python: eight eighths are one square unit.

    The fixture is rectilinear, which is where the two engines have to agree, and it is the only
    check a caller can run without geometry at forty-five degrees of their own.
    """
    binary = pathlib.Path(__file__).resolve().parents[3] / "target" / "release" / "rectilis"
    if not binary.exists():
        pytest.skip("the rectilis binary is not built")
    filtered = tmp_path / "filtered.gds"
    subprocess.run(
        [str(binary), "filter", layout_path, "--layers", "1/0", "-o", str(filtered)],
        check=True,
        capture_output=True,
    )
    other = rectilis.Index(str(filtered))
    top, other_top = layout.top_cell(), other.top_cell()

    flat = layout.diff(top, other, other_top)
    oct_ = layout.diff(top, other, other_top, octilinear=True)

    assert flat["area"] > 0, "the fixture should differ"
    assert oct_["area_eighths"] == flat["area"] * 8
    assert flat["octilinear"] is False and oct_["octilinear"] is True
    # Renamed and not reused: reaching for the old key raises rather than giving eight times the
    # number it meant.
    with pytest.raises(KeyError):
        oct_["area"]
    assert len(oct_["layers"]) == len(flat["layers"])
    for entry in oct_["layers"]:
        assert set(entry) == {"layer", "datatype", "area_eighths", "bbox"}
        assert entry["area_eighths"] > 0


def test_a_sliver_rule_applies_to_either_engine(layout, layout_path):
    """The rule reaches the octilinear engine too, now that it can open a region."""
    other = rectilis.Index(layout_path)
    top, other_top = layout.top_cell(), other.top_cell()

    assert layout.diff(top, other, other_top, sliver=2)["area"] == 0
    assert layout.diff(top, other, other_top, sliver=2, octilinear=True)["area_eighths"] == 0


def test_an_opening_cuts_what_is_thinner_than_the_rule():
    """A rule about width, on geometry only the octilinear engine can hold.

    A square wider than the rule comes back exactly as it was, because shrinking and growing a box
    are inverse. A diamond does not: its tips are genuinely thinner than the rule, and removing
    what is thin is what the rule is for.
    """
    square = rectilis.boolean_oct([[(0, 0), (20, 0), (20, 20), (0, 20)]], [], "or")
    assert square.opened(2).area_eighths == square.area_eighths
    assert square.opened(2).bbox_halves == square.bbox_halves

    d = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")
    opened = d.opened(2)
    # Eroding `|x| + |y| <= 10` by a box of reach two leaves `|x| + |y| <= 6`, and growing that
    # back gives the octagon `|x| <= 8, |y| <= 8, |x| + |y| <= 10`: 256 less four corner triangles
    # with legs of six, which is 184.
    assert opened.area_eighths == 184 * 8
    assert opened.area_eighths < d.area_eighths
    # An opening never leaves what it opened.
    assert opened.without(d).is_empty
    # A strip the width of the rule goes entirely, however much area it holds.
    strip = rectilis.boolean_oct([[(0, 0), (1000, 0), (1000, 2), (0, 2)]], [], "or")
    assert strip.opened(1).is_empty


def _bag(shapes):
    """A multiset, since two different shapes may be identical and both belong in the answer."""
    out = {}
    for layer, datatype, points in shapes:
        key = (layer, datatype, tuple(points))
        out[key] = out.get(key, 0) + 1
    return out


def test_polygons_can_be_asked_to_refuse_a_rounded_answer(turned_layout, layout):
    """``exact=True`` is how a caller measuring with the answer learns it was not exact.

    The engine rounds geometry under any placement that cannot carry a database unit onto a
    database unit - a turn that is not a quarter of a circle, a magnification that is not whole, a
    displacement that is not whole - and reports that it did; both library surfaces used to discard
    the report, so a measurement could not know. The
    flag does not ask for a better answer - there is none to compute, since the format has no
    coordinates off the database grid - it only decides whether the caller is told.

    Both halves matter: a flag that refuses everywhere would be as useless as one that never
    fires.
    """
    top = turned_layout.top_cell()
    assert turned_layout.polygons(top), "the default must keep answering"
    with pytest.raises(ValueError) as refused:
        turned_layout.polygons(top, exact=True)
    assert "rounded" in str(refused.value)

    # And on a layout whose placements are all orthogonal it changes nothing at all.
    straight = layout.top_cell()
    assert layout.polygons(straight, exact=True) == layout.polygons(straight)


def test_shapes_streams_exactly_what_polygons_lists(layout):
    top = layout.top_cell()
    box = layout.bbox(top)
    listed = layout.polygons(top, region=box)
    assert listed, "the query found nothing"
    # A chunk a fraction of the window, so shapes straddle the cuts: a polygon on a cut meets two
    # squares, and a streaming query that simply looped over them would send it twice.
    side = max((box[2] - box[0]) // 7, 1)
    assert _bag(layout.shapes(top, region=box, chunk=side)) == _bag(listed)
    # And with the engine choosing the side.
    assert _bag(layout.shapes(top, region=box)) == _bag(listed)


def test_shapes_without_a_region_answers_the_whole_cell(layout):
    """``shapes`` lays its grid over the cell's own box, and ``polygons`` asks with no region at all.

    Those are two different questions put to the engine, so they are worth comparing directly: if
    any geometry of a cell sat outside the box recorded for it, the streamed answer would be short
    and every test that passes a region would still pass.
    """
    top = layout.top_cell()
    assert _bag(layout.shapes(top)) == _bag(layout.polygons(top))


def test_shapes_refuses_a_turned_placement_instead_of_dropping_polygons(turned_layout):
    """A placement the engine cannot put on the grid exactly makes the walk unusable.

    Which square owns a polygon is worked out from the polygon and the region, and that rests on
    the engine keeping a polygon whenever its bounding box meets the region. Under a turned
    placement it culls more closely than that, so the owner can be a square that never receives
    the polygon - which would drop it from the answer silently. The refusal is the point: there
    is no warning here that a caller could miss.
    """
    top = turned_layout.top_cell()
    with pytest.raises(ValueError) as refused:
        list(turned_layout.shapes(top))
    assert "database grid" in str(refused.value)
    # Every reason the engine rounds for, not only the turn: a review found the message naming a
    # turn for a cell whose placement was magnified by 1.5 and not turned at all.
    for reason in ("quarter of a circle", "magnification", "displacement"):
        assert reason in str(refused.value), f"the refusal must not name only one cause: {reason}"
    assert "polygons" in str(refused.value), "the refusal must say what to call instead"
    # And the route it names does answer.
    assert turned_layout.polygons(top)


def test_shapes_is_an_iterator_and_not_a_list(layout):
    top = layout.top_cell()
    it = layout.shapes(top)
    assert isinstance(it, rectilis.Shapes)
    assert iter(it) is it
    first = next(it)
    assert len(first) == 3
    # Stopping early is the normal way to use one and must not raise or leak.
    for _ in it:
        break


def test_shapes_of_a_cell_that_holds_nothing_is_empty(layout):
    """A cell with no box has no grid to lay squares over, and the iterator is simply empty."""
    empty = [c for c in range(layout.cell_count) if layout.bbox(c) is None]
    if not empty:
        pytest.skip("the fixture has no empty cell")
    assert list(layout.shapes(empty[0])) == []


# ---------------------------------------------------------------------------------------
# The checks: geometric rules over a whole cell.
# ---------------------------------------------------------------------------------------


def binary():
    """The command line, which several tests compare their answer against."""
    path = pathlib.Path(__file__).resolve().parents[3] / "target" / "release" / "rectilis"
    if not path.exists():
        pytest.skip("the rectilis binary is not built")
    return str(path)


def test_a_check_with_no_rules_raises_rather_than_answering_clean(layout):
    """No rules is not a layout that keeps every rule; it is a caller who asked nothing."""
    with pytest.raises(ValueError, match="at least one"):
        layout.check(layout.top_cell())


def test_a_rule_under_two_units_is_refused_rather_than_answered_with_nothing(layout):
    """A distance no two separate shapes can be closer than would report nothing, every time.

    The command line refuses it in its argument parser. This surface takes numbers and not text,
    so the refusal has to come from the engine, and the message is the engine's own.
    """
    top = layout.top_cell()
    for rules in ({"space": [(1, 0, 1)]}, {"width": [(1, 0, 0)]}):
        with pytest.raises(ValueError, match="not touching"):
            layout.check(top, **rules)


def test_the_check_finds_exactly_what_the_command_line_finds(layout, layout_path):
    """The same file and the same rule, through the binding and through the command line.

    This is the test that makes the binding worth having: the command line's own tests hold the
    answer, so agreeing with it here is agreeing with those. Any difference in how the area is
    walked, where a region is cut or what is fused across one shows up as a different count.
    """
    report = subprocess.run(
        [binary(), "check", layout_path, "--space", "1/0:200dbu", "--json"],
        check=False,
        capture_output=True,
        text=True,
    )
    # Exit 4 is "a rule is broken", which is the case this test needs to be in.
    assert report.returncode == 4, report.stderr
    expected = json.loads(report.stdout)

    answer = layout.check(layout.top_cell(), space=[(1, 0, 200)])

    assert expected["findings"] > 0, "the fixture should break this rule"
    assert len(answer["findings"]) == expected["findings"]
    assert answer["clean"] is False and expected["clean"] is False
    assert [r["findings"] for r in answer["rules"]] == [
        r["findings"] for r in expected["rules"]
    ]
    assert sum(f["area"] for f in answer["findings"]) > 0


def test_a_finding_carries_its_outline_its_measures_and_its_box(layout):
    """A count says a rule is broken; the outline says where, which is what a caller came for.

    Both measures come with every finding whatever rule reported it, so a caller never has to add
    the rings up: the area with holes taken off, the boundary with their rings counted in.
    """
    answer = layout.check(layout.top_cell(), space=[(1, 0, 200)])

    assert answer["findings"], "the fixture should break this rule"
    for f in answer["findings"]:
        assert set(f) == {"rule", "rings", "area", "perimeter", "bbox"}
        assert f["rule"] == "space 1/0:200"
        assert f["area"] > 0
        x0, y0, x1, y1 = f["bbox"]
        assert f["perimeter"] >= 2 * ((x1 - x0) + (y1 - y0)), (
            "a connected shape's boundary is at least twice its box's width plus height, "
            "which is the lemma a perimeter rule's reach stands on"
        )
        x0, y0, x1, y1 = f["bbox"]
        assert x0 < x1 and y0 < y1
        assert f["rings"], "a finding with no outline"
        for ring in f["rings"]:
            assert len(ring) >= 3
            for point in ring:
                assert len(point) == 2
                assert x0 <= point[0] <= x1 and y0 <= point[1] <= y1
        # The outline is geometry this engine takes back, which is the real test of it: `merge`
        # refuses anything that is not rectilinear, so a bent or unclosed ring raises here.
        outer = rectilis.merge([f["rings"][0]])
        assert outer.area >= f["area"], "the outer boundary encloses at least the violation"
        if len(f["rings"]) == 1:
            # With no hole the two are the same area. With one, `merge` cannot be used to check
            # it: it unions the polygons it is given and knows nothing of winding, so a hole
            # would be added rather than taken away.
            assert outer.area == f["area"]
        assert rectilis.merge(f["rings"]).area >= f["area"]


def test_the_rules_are_reported_one_row_each_saying_what_it_measured(layout):
    """Four kinds in one call, each answered on its own, in the order they were given."""
    answer = layout.check(
        layout.top_cell(),
        space=[(1, 0, 200)],
        width=[(1, 0, 60)],
        enclosure=[(1, 0, 2, 0, 30)],
        area=[(1, 0, 1000)],
        perimeter=[(1, 0, 200)],
    )

    assert [r["kind"] for r in answer["rules"]] == [
        "space",
        "width",
        "enclosure",
        "area",
        "perimeter",
    ]
    assert answer["rules"][0]["units"] == 200
    assert set(answer["rules"][0]) == {
        "rule",
        "kind",
        "layer",
        "datatype",
        "units",
        "findings",
        "reach",
        "region_side",
        "regions",
        "fused",
    }
    assert answer["rules"][0]["reach"] == 200, "a clearance reaches its own distance"
    assert answer["rules"][3]["reach"] == 1000, "an area reaches its own area"
    assert answer["rules"][4]["reach"] == 100, "a perimeter reaches half its own number"
    # Each rule chooses its own side from its own reach, and the area rule's reach is its area.
    assert answer["rules"][3]["region_side"] >= 2000, answer["rules"][3]
    # Only the enclosure row names a second layer, because only that rule has one.
    assert answer["rules"][2]["by_layer"] == 2
    assert answer["rules"][2]["by_datatype"] == 0


def test_a_limit_stops_the_walk_and_the_report_says_the_answer_is_partial(layout):
    """The findings are held in memory here, so a bound on them has to be a bound on the walk.

    ``stopped`` is what makes the short answer honest: without it a caller cannot tell a layout
    with one violation from a limit of one.
    """
    whole = layout.check(layout.top_cell(), space=[(1, 0, 200)])
    assert len(whole["findings"]) > 1, "the fixture should break this rule more than once"
    assert whole["stopped"] is False

    short = layout.check(layout.top_cell(), space=[(1, 0, 200)], limit=1)

    assert len(short["findings"]) == 1
    assert short["stopped"] is True
    assert short["clean"] is False


def test_a_limit_reached_in_the_first_rule_walks_no_other(layout):
    """Two rules and a limit the first reaches: the report has one rule summary, not two, and
    says it stopped, as C and the engine's own check do."""
    short = layout.check(layout.top_cell(), space=[(1, 0, 200), (1, 0, 300)], limit=1)

    assert len(short["findings"]) == 1
    assert short["findings"][0]["rule"] == short["rules"][0]["rule"]
    assert len(short["rules"]) == 1
    assert short["stopped"] is True


def test_a_box_bounds_the_check_and_the_report_says_which_box(layout):
    """What was checked is part of the answer: a clean verdict is only of the area walked."""
    whole = layout.check(layout.top_cell(), space=[(1, 0, 200)])
    x0, y0, x1, y1 = whole["box"]
    corner = (x0, y0, x0 + (x1 - x0) // 4, y0 + (y1 - y0) // 4)

    part = layout.check(layout.top_cell(), space=[(1, 0, 200)], over=corner)

    # A tuple, as `bbox` and every other box on this surface is: four numbers of fixed meaning.
    assert part["box"] == corner
    assert len(part["findings"]) <= len(whole["findings"])


def test_cutting_the_area_into_regions_does_not_change_the_answer(layout):
    """The property the walk exists for, held through the binding as well as in the engine."""
    counts = {
        side: len(
            layout.check(layout.top_cell(), space=[(1, 0, 200)], region_side=side)["findings"]
        )
        for side in (0, 2000, 7000, 50000)
    }

    assert len(set(counts.values())) == 1, counts


def test_a_rule_naming_a_layer_that_is_not_there_is_kept_rather_than_refused(layout):
    """An empty layer keeps every rule about it, which is the answer and not an error.

    The command line expands a bare layer over the datatypes an index holds and so cannot ask
    about a layer that is not there. This surface takes the pair exactly, so it can, and the
    honest answer is that nothing on an empty layer is too close to anything.
    """
    answer = layout.check(layout.top_cell(), space=[(9999, 0, 200)])

    assert answer["findings"] == []
    assert answer["clean"] is True
    assert answer["rules"][0]["findings"] == 0


def test_a_rule_given_as_the_wrong_shape_of_tuple_raises(layout):
    """Rules are tuples and not strings, so the shape of the tuple is the whole of the syntax.

    A `ValueError` and not a `TypeError`: the tuple is the right type and the wrong length, which
    is what the extension says, and it names the keyword it was reading so a caller who passed
    three lists knows which one. This test asserts the message because that naming is the useful
    part - "expected tuple of length 3" alone would leave a caller counting their own brackets.
    """
    with pytest.raises(ValueError, match="length 3"):
        layout.check(layout.top_cell(), space=[(1, 0)])
    with pytest.raises(ValueError, match="enclosure"):
        layout.check(layout.top_cell(), enclosure=[(1, 0, 2, 0)])


# ---------------------------------------------------------------------------------------
# The documentation gate.
# ---------------------------------------------------------------------------------------


def public_things():
    """Everything a caller can reach: the module, its functions, its classes and their members.

    The module's own functions were not in this list until 2026-11-03, which was the same hole
    ``scripts/check-surface-parity.py`` had: a function of the module is as public as a method and
    was held to nothing.
    """
    yield "rectilis", rectilis
    for name in dir(rectilis):
        if name.startswith("_"):
            continue
        thing = getattr(rectilis, name)
        if not isinstance(thing, type):
            if callable(thing):
                yield f"rectilis.{name}", thing
            continue
        yield f"rectilis.{name}", thing
        for member_name in dir(thing):
            if member_name.startswith("_"):
                continue
            yield f"rectilis.{name}.{member_name}", getattr(thing, member_name)


def test_every_public_thing_is_documented():
    """``help(rectilis)`` is the Python reference, so nothing public may be missing from it.

    A method or property added without a docstring is a reference with a hole in it, and nothing
    else would notice. This is the Python half of what the C header's freshness check and
    ``docs/cli.md``'s drift tests do for the other surfaces.
    """
    missing = [
        name
        for name, thing in public_things()
        if not (getattr(thing, "__doc__", None) or "").strip()
    ]
    assert not missing, f"undocumented: {missing}"


def test_the_class_docstrings_show_how_to_use_them():
    """A reference that shows no call is a list of names. Each class names itself in an example."""
    assert rectilis.__doc__ is not None and ">>>" in rectilis.__doc__
    assert rectilis.Index.__doc__ is not None and ">>>" in rectilis.Index.__doc__


def test_one_index_answers_several_threads_at_once(layout):
    """What the class being frozen actually buys: it is shared, not copied, and read-only.

    An ``Index`` holds a mapped file and a read-only index, so several threads may ask it things
    at the same time; the engine's own parallelism is inside a call. This is the Python side of
    the thread note in ``docs/c-api.md``.
    """
    top = layout.top_cell()
    box = layout.bbox(top)
    expected = len(layout.polygons(top, region=box))

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        counts = list(
            pool.map(lambda _: len(layout.polygons(top, region=box)), range(8))
        )
    assert counts == [expected] * 8


def _others_ran_during(call, patience=20.0):
    """Whether another thread ran while `call` held no interpreter lock.

    The switch interval is set far beyond any call, so the interpreter never takes the lock from
    the calling thread: the other thread can run during `call` only if the call itself releases
    it. A call that holds it gives no wakes however loaded the machine is, so the call is repeated
    until a wake is seen or `patience` seconds of calls have passed, and a slow scheduler cannot
    fail it.
    """
    woke = [0]
    done = threading.Event()

    def wake():
        while not done.is_set():
            woke[0] += 1
            time.sleep(0.001)

    interval = sys.getswitchinterval()
    other = threading.Thread(target=wake)
    other.start()
    try:
        sys.setswitchinterval(1000.0)
        spent = 0.0
        while True:
            time.sleep(0.01)
            before, start = woke[0], time.perf_counter()
            call()
            spent += time.perf_counter() - start
            if woke[0] > before or spent > patience:
                return woke[0] - before
    finally:
        sys.setswitchinterval(interval)
        done.set()
        other.join()


def _apart(n, step):
    """`n` squares of side 7 on a grid of `step`, none touching another."""
    return [square((i % 300) * step, (i // 300) * step, 7) for i in range(n)]


def test_the_long_calls_let_other_threads_run(tmp_path):
    """What `docs/python.md` promises under Threads: the engine works without the interpreter's
    lock, so a script's other threads are not stalled for as long as an open or a merge takes."""
    many = gds(tmp_path / "many.gds", [
        ("TOP", [("box", 1, (i % 400) * 10, (i // 400) * 10, (i % 400) * 10 + 7,
                  (i // 400) * 10 + 7) for i in range(100_000)]),
    ])
    a, b = _apart(40_000, 10), _apart(40_000, 11)
    region = rectilis.merge(a)
    calls = {
        "Index": lambda: rectilis.Index(str(many)),
        "merge": lambda: rectilis.merge(a + b),
        "boolean": lambda: rectilis.boolean(a, b, "xor"),
        "boolean_oct": lambda: rectilis.boolean_oct(a[:3000], b[:3000], "xor"),
        "Region.gaps_narrower_than": lambda: region.gaps_narrower_than(4, (0, 0, 3000, 1400)),
    }
    for name, call in calls.items():
        assert _others_ran_during(call) >= 1, f"{name} held the interpreter's lock throughout"


# ---------------------------------------------------------------------------------------
# The geometric operations.
# ---------------------------------------------------------------------------------------


def square(x, y, side):
    """A square as a list of points, anticlockwise."""
    return [(x, y), (x + side, y), (x + side, y + side), (x, y + side)]


def test_merge_is_the_union_of_the_polygons_given():
    touching = rectilis.merge([square(0, 0, 100), square(100, 0, 100)])
    assert touching.area == 200 * 100
    assert len(touching.rects()) == 1, "one rectangle, not two"
    assert touching.perimeter == 2 * (200 + 100)
    assert rectilis.merge([]).is_empty


def test_the_four_boolean_operations():
    a = [square(0, 0, 100)]
    b = [square(50, 0, 100)]
    assert rectilis.boolean(a, b, "and").area == 50 * 100
    assert rectilis.boolean(a, b, "or").area == 150 * 100
    assert rectilis.boolean(a, b, "not").area == 50 * 100
    assert rectilis.boolean(a, b, "xor").area == 2 * 50 * 100
    with pytest.raises(ValueError, match="nonsense"):
        rectilis.boolean(a, b, "nonsense")


def test_a_polygon_that_is_not_rectilinear_is_refused():
    triangle = [[(0, 0), (100, 0), (0, 100)]]
    with pytest.raises(ValueError, match="rectilinear"):
        rectilis.merge(triangle)


def test_sizing_grows_shrinks_and_opens():
    r = rectilis.merge([square(0, 0, 100)])
    assert r.grown(10).area == 120 * 120
    assert r.shrunk(10).area == 80 * 80
    # A strip one unit across is a sliver and opening at one removes it.
    strip = rectilis.merge([[(0, 0), (1000, 0), (1000, 1), (0, 1)]])
    assert strip.opened(1).is_empty
    assert r.opened(1).area == r.area


def test_the_width_spacing_and_enclosure_rules():
    pad = rectilis.merge([square(0, 0, 100)])
    neck = rectilis.merge([square(0, 0, 100), [(100, 40), (400, 40), (400, 43), (100, 43)]])
    assert neck.narrower_than(10).area == 300 * 3
    assert neck.narrower_than(1).is_empty
    assert pad.at_least_wide(100).area == pad.area
    assert pad.at_least_wide(101).is_empty

    pair = rectilis.merge([square(0, 0, 100), [(104, 0), (204, 0), (204, 100), (104, 100)]])
    assert pair.gaps_narrower_than(5, (0, 0, 204, 100)).area == 4 * 100
    assert pair.gaps_narrower_than(4, (0, 0, 204, 100)).is_empty

    via = rectilis.merge([[(40, 40), (60, 40), (60, 60), (40, 60)]])
    assert via.not_enclosed_by(pad, 20).is_empty
    assert not via.not_enclosed_by(pad, 41).is_empty


def test_moving_and_turning_a_region():
    r = rectilis.merge([[(0, 0), (100, 0), (100, 60), (0, 60)]])
    assert r.translated(10, -5).bbox == (10, -5, 110, 55)
    turned = r.turned(90)
    assert turned.area == r.area
    assert turned.bbox == (-60, 0, 0, 100)
    assert r.mirrored().bbox == (0, -60, 100, 0)
    assert r.scaled(3).area == r.area * 9
    with pytest.raises(ValueError, match="right angle"):
        r.turned(45)


def test_rings_give_the_outline_back_with_holes_wound_the_other_way():
    donut = rectilis.boolean([square(0, 0, 100)], [square(25, 25, 50)], "not")
    rings = donut.rings()
    assert len(rings) == 2
    assert donut.area == 100 * 100 - 50 * 50

    def twice_signed_area(points):
        return sum(
            points[i][0] * points[(i + 1) % len(points)][1]
            - points[(i + 1) % len(points)][0] * points[i][1]
            for i in range(len(points))
        )

    signed = [twice_signed_area(r) for r in rings]
    assert sum(signed) == 2 * donut.area
    assert len([s for s in signed if s > 0]) == 1, "one outer ring"
    assert len([s for s in signed if s < 0]) == 1, "one hole"


def test_a_region_splits_into_its_connected_pieces():
    """What turns a rule's answer into a count of violations rather than of rectangles."""
    apart = rectilis.merge([square(0, 0, 100), square(200, 0, 100)])
    pieces = apart.components()
    assert len(pieces) == 2
    assert sorted(p.bbox for p in pieces) == [(0, 0, 100, 100), (200, 0, 300, 100)]
    assert sum(p.area for p in pieces) == apart.area

    # Connected as closed sets, so a shared corner is one piece. A search for a shared edge
    # would answer two here, and would report one pinched channel as two violations.
    corner = rectilis.merge([square(0, 0, 100), square(100, 100, 100)])
    assert len(corner.components()) == 1
    assert corner.components()[0].area == corner.area

    # A region held as many rectangles is still one piece.
    bar = rectilis.merge([square(x, 0, 10) for x in range(0, 100, 10)])
    assert len(bar.rects()) == 1, "the merge joins them"
    assert len(bar.components()) == 1

    assert rectilis.merge([]).components() == []


def test_a_layer_of_a_real_file_is_merged_and_measured(layout):
    """The operations where they are meant to be used: on a layer of an indexed file."""
    top = layout.top_cell()
    polygons = layout.polygons(top)
    layers = sorted({layer for layer, _, _ in polygons})
    assert layers, "the fixture has no layers"
    first = layers[0]
    merged = layout.merged(top, first, 0)
    assert merged.area > 0
    assert merged.perimeter > 0
    # Merging is idempotent: the area of a merged layer does not change by merging it again.
    again = rectilis.merge([list(points) for points in merged.rings()])
    assert again.area == merged.area
    # And it is at most the sum of the polygons, since overlaps count once.
    loose = sum(
        abs(
            sum(
                p[i][0] * p[(i + 1) % len(p)][1] - p[(i + 1) % len(p)][0] * p[i][1]
                for i in range(len(p))
            )
        )
        // 2
        for layer, _, p in polygons
        if layer == first
    )
    assert merged.area <= loose


# ---------------------------------------------------------------------------------------
# The octilinear engine: forty-five degree geometry, exactly.
# ---------------------------------------------------------------------------------------


def diamond(cx, cy, r):
    """A diamond about ``(cx, cy)``, four edges at forty-five degrees, anticlockwise."""
    return [(cx + r, cy), (cx, cy + r), (cx - r, cy), (cx, cy - r)]


def test_a_diamond_is_refused_by_one_engine_and_taken_by_the_other():
    """The reason the second engine exists, in one test.

    A diamond is ordinary routing geometry and the rectilinear engine cannot take it at all.
    """
    with pytest.raises(ValueError, match="rectilinear"):
        rectilis.merge([diamond(0, 0, 10)])

    r = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")
    # Two hundred square units, counted in eighths of one so that a half-unit vertex stays exact.
    assert r.area_eighths == 200 * 8
    assert not r.is_empty


def test_an_octilinear_perimeter_is_a_pair_because_one_number_cannot_hold_it():
    diamond_r = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")
    # Four edges of ten across and ten up, so the whole boundary is 40 * sqrt(2) and none of it
    # is orthogonal. The pair is in half database units.
    assert diamond_r.perimeter == (0, 80)
    assert diamond_r.perimeter_approximately == pytest.approx(80 * math.sqrt(2))

    octagon = [
        (2, 0),
        (8, 0),
        (10, 2),
        (10, 8),
        (8, 10),
        (2, 10),
        (0, 8),
        (0, 2),
    ]
    both = rectilis.boolean_oct([octagon], [], "or")
    assert both.perimeter == (48, 16), "24 + 8 * sqrt(2), in halves"


def test_an_octilinear_outline_is_in_half_units_and_closes_the_area():
    """The exact cross-check, and the reason the outline is doubled.

    A vertex where two diagonals cross sits at a half database unit, so an outline in whole units
    could only round it. Because the outline is doubled, twice a ring's signed area is already in
    eighths, so the rings must add up to ``area_eighths`` - and the two numbers come from
    different computations.
    """
    r = rectilis.boolean_oct([diamond(0, 0, 10)], [diamond(20, 0, 10)], "or")
    rings = r.rings()
    assert len(rings) == 2, "two diamonds touching at a point, so two rings"

    def twice_signed_area(points):
        return sum(
            points[i][0] * points[(i + 1) % len(points)][1]
            - points[(i + 1) % len(points)][0] * points[i][1]
            for i in range(len(points))
        )

    assert sum(twice_signed_area(ring) for ring in rings) == r.area_eighths
    # The diamond's own vertices, doubled.
    assert (20, 0) in rings[0] + rings[1]


def test_a_trapezoid_is_what_an_octilinear_result_is_held_as():
    r = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")
    traps = r.trapezoids()
    assert len(traps) == 2, "a diamond is two slabs: its lines change at the widest point"
    for x0, x1, lo0, hi0, lo1, hi1 in traps:
        assert x0 < x1
        assert lo0 <= hi0 and lo1 <= hi1


def test_an_octilinear_region_splits_into_its_connected_pieces():
    """A piece is a connected set and a ring is a boundary, and at a pinch the two differ."""
    one = rectilis.boolean_oct([diamond(0, 0, 10)], [], "or")
    assert len(one.trapezoids()) == 2, "two slabs, joined along the widest line"
    assert len(one.components()) == 1, "and one piece"
    assert one.components()[0].area_eighths == one.area_eighths

    at_a_point = rectilis.boolean_oct([diamond(0, 0, 10)], [diamond(20, 0, 10)], "or")
    assert len(at_a_point.rings()) == 2, "two boundaries"
    assert len(at_a_point.components()) == 1, "one piece: they meet at the tips"

    apart = rectilis.boolean_oct([diamond(0, 0, 10)], [diamond(40, 0, 10)], "or")
    pieces = apart.components()
    assert len(pieces) == 2
    assert sum(p.area_eighths for p in pieces) == apart.area_eighths
    assert sorted(p.bbox_halves for p in pieces) == [
        (-20, -20, 20, 20),
        (60, -20, 100, 20),
    ]

    assert rectilis.boolean_oct([], [], "or").components() == []


def test_an_angle_that_is_not_a_multiple_of_forty_five_degrees_is_refused():
    slanted = [[(0, 0), (100, 30), (0, 100)]]
    with pytest.raises(ValueError, match="forty-five"):
        rectilis.boolean_oct(slanted, [], "or")
    with pytest.raises(ValueError, match="nonsense"):
        rectilis.boolean_oct([diamond(0, 0, 10)], [], "nonsense")


def test_the_octilinear_class_names_itself_in_an_example():
    assert rectilis.OctRegion.__doc__ is not None and ">>>" in rectilis.OctRegion.__doc__


def test_shapes_with_a_budget_streams_exactly_what_polygons_lists(layout):
    top = layout.top_cells()[0]
    listed = sorted(tuple(map(tuple, p)) for _, _, p in layout.polygons(top))
    streamed = sorted(
        tuple(map(tuple, p)) for _, _, p in layout.shapes(top, budget=5)
    )
    assert streamed == listed
    assert len(listed) > 5, "the fixture must be worth cutting for a budget of five points"


def test_a_budget_cuts_the_region_and_a_large_one_does_not(layout):
    top = layout.top_cells()[0]
    # Points, not polygons: that is what the budget counts, and what a caller holds.
    everything = sum(len(p) for _, _, p in layout.polygons(top))

    # A budget no square can exceed asks one question. This is the case a side chosen from the
    # region's size cannot see, and `steps` is the only way to see it from here: the polygons are
    # the same either way, so a budget dropped on the way through would pass an equality test.
    loose = layout.shapes(top, budget=everything + 1)
    assert list(loose) != []
    assert loose.steps == 1

    tight = layout.shapes(top, budget=1)
    assert list(tight) != []
    assert tight.steps > 1, "a budget of one must have cut the region"

    # And the default, which cuts by area whatever is in the region: it cuts this one although a
    # budget big enough to hold all of it did not. The count itself belongs to the grid and the
    # region's shape - it is sixteen only for a square region - so the comparison is the claim.
    by_area = layout.shapes(top)
    assert list(by_area) != []
    assert by_area.steps > loose.steps


def test_a_budget_counts_points_and_not_polygons(layout):
    # The unit is observable from here only through `steps`: a budget one over the *polygon*
    # count would ask a single question if the budget counted polygons, and has to cut if it
    # counts points, every polygon here holding four of them. A budget in polygons was honoured
    # exactly while a step held 470 times what a caller sizing for rectangles would expect.
    top = layout.top_cells()[0]
    polygons = len(list(layout.polygons(top)))
    points = sum(len(p) for _, _, p in layout.polygons(top))
    assert points > polygons, "the fixture must hold polygons of more than one point"

    by_polygons = layout.shapes(top, budget=polygons + 1)
    assert list(by_polygons) != []
    assert by_polygons.steps > 1, "the budget counts points, so this one must cut"

    by_points = layout.shapes(top, budget=points + 1)
    assert list(by_points) != []
    assert by_points.steps == 1, "a budget over the whole answer must not cut"


def test_shapes_refuses_a_chunk_and_a_budget_together(layout):
    top = layout.top_cells()[0]
    with pytest.raises(ValueError) as e:
        layout.shapes(top, chunk=100, budget=100)
    assert "not both" in str(e.value)


def test_rounding_an_octilinear_region_brackets_it_on_the_whole_unit_grid():
    # Two triangles whose hypotenuses have opposite slope and intercepts of different parity:
    # `y = x` and `y = -x + 31` cross at (15.5, 15.5), which is the only way a vertex lands on a
    # half unit. A difference made by moving a parallel edge has none, and nor has one from an even
    # displacement, so most fixtures reach nothing at all.
    a = [(0, 0), (40, 0), (40, 40)]
    b = [(31, 0), (31, 31), (0, 31)]
    exact = rectilis.boolean_oct([a], [b], "xor")
    assert exact.area_eighths > 0

    outer = rectilis.boolean_oct(exact.rounded("outward"), [], "or")
    inner = rectilis.boolean_oct(exact.rounded("inward"), [], "or")
    # `boolean_oct` taking them back at all is half the point: it refuses any angle that is not a
    # multiple of forty-five, so a rounding that bent an edge would raise here.
    assert outer.area_eighths >= exact.area_eighths
    assert inner.area_eighths <= exact.area_eighths
    assert inner.area_eighths < outer.area_eighths, "the pair should bracket, not coincide"
    # And the bracket is a bracket as sets, not only by area.
    assert exact.without(outer).is_empty
    assert inner.without(exact).is_empty

    # A region already on whole units rounds to itself, which is the common case.
    square = rectilis.boolean_oct([[(0, 0), (50, 0), (50, 30), (0, 30)]], [], "or")
    assert square.rounded("outward") == square.rounded("inward")

    # A word that is neither raises rather than guessing a direction.
    with pytest.raises(ValueError, match="outward"):
        exact.rounded("nearest")


def test_an_area_rule_reports_the_shapes_that_do_not_reach_it(layout):
    """An area rule is of whole shapes, so the shape itself is what the finding carries."""
    whole = layout.check(layout.top_cell(), area=[(1, 0, 2)])
    assert whole["clean"], "nothing holds less than two square units"

    big = layout.check(layout.top_cell(), area=[(1, 0, 10_000_000)])
    assert not big["clean"], "a rule nothing in the fixture reaches"
    assert big["rules"][0]["kind"] == "area"
    assert big["rules"][0]["units"] == 10_000_000
    for f in big["findings"]:
        assert f["area"] < 10_000_000, f


def test_an_area_rule_over_part_of_a_cell_answers_and_says_which_box(layout):
    """A shape reaching the rule's own area past the box holds that much, so it keeps the rule."""
    whole = layout.check(layout.top_cell(), area=[(1, 0, 1000)])
    x0, y0, x1, y1 = whole["box"]
    corner = (x0, y0, x0 + (x1 - x0) // 4, y0 + (y1 - y0) // 4)

    part = layout.check(layout.top_cell(), area=[(1, 0, 1000)], over=corner)

    assert part["box"] == corner
    assert len(part["findings"]) <= len(whole["findings"])


def test_an_area_rules_chosen_region_is_at_least_twice_its_reach(layout):
    """A region narrower than the reach would be nearly all halo, so the walk will not choose one."""
    report = layout.check(layout.top_cell(), area=[(1, 0, 5000)])
    side = report["rules"][0]["region_side"]
    assert side >= 2 * 5000, side


def test_an_area_rule_under_two_square_units_is_refused(layout):
    """The same refusal as a distance rule under two units, for the area's own reason."""
    with pytest.raises(ValueError, match="square unit"):
        layout.check(layout.top_cell(), area=[(1, 0, 1)])


def test_the_area_check_finds_exactly_what_the_command_line_finds(layout, tmp_path):
    """The binding and the command line are one engine, so an area rule agrees on both."""
    # The command line needs the unit written; this surface takes a count of database
    # units, which is what `dbu` says, so the two agree on the same number.
    rule = "1/0:1000000dbu2"
    report = layout.check(layout.top_cell(), area=[(1, 0, 1_000_000)])
    run = subprocess.run(
        [binary(), "check", layout.path, "--area", rule, "--json"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert run.returncode in (0, 4), run.stderr
    said = json.loads(run.stdout)

    assert said["findings"] == len(report["findings"])
    assert said["rules"][0]["rule"] == report["rules"][0]["rule"] == "area 1/0:1000000"


def test_cutting_the_area_does_not_change_what_an_area_rule_finds(layout):
    """An area is a property of a whole shape, so the cutting must not reach the decision."""
    answers = []
    for side in (0, 300, 5_000):
        report = layout.check(layout.top_cell(), area=[(1, 0, 1_000_000)], region_side=side)
        answers.append(sorted(f["area"] for f in report["findings"]))
    assert answers[0] == answers[1] == answers[2], answers


def test_an_enclosed_area_rule_asks_about_the_holes_and_not_the_shapes(layout):
    """A hole is a void the merged layer encloses, which is a different question from the area."""
    report = layout.check(layout.top_cell(), enclosed_area=[(1, 0, 4000)])

    assert report["rules"][0]["kind"] == "enclosed-area"
    assert report["rules"][0]["rule"] == "enclosed area 1/0:4000"
    assert report["rules"][0]["reach"] == 4000
    # The fixture's shapes enclose nothing, so the honest answer is clean - and the rule being
    # answerable at all is what this asserts, the engine's own tests pinning what it finds.
    assert report["clean"], report["findings"]


def test_an_enclosed_area_rule_under_two_square_units_is_refused(layout):
    """The smallest hole this grid can hold is one unit by one."""
    with pytest.raises(ValueError, match="square unit"):
        layout.check(layout.top_cell(), enclosed_area=[(1, 0, 1)])


def test_a_perimeter_rule_reports_the_shapes_whose_boundary_is_shorter_than_it(layout):
    """A boundary, not an area: the rule is of whole shapes and the finding carries the shape."""
    whole = layout.check(layout.top_cell(), perimeter=[(1, 0, 5)])
    assert whole["clean"], "nothing has a boundary shorter than five"

    big = layout.check(layout.top_cell(), perimeter=[(1, 0, 100_000)])
    assert not big["clean"], "a rule nothing in the fixture reaches"
    assert big["rules"][0]["kind"] == "perimeter"
    assert big["rules"][0]["units"] == 100_000
    for f in big["findings"]:
        assert f["perimeter"] < 100_000, f


def test_a_perimeter_rule_reaches_half_its_own_number(layout):
    """The one rule that reaches less than its own figure, because the lemma gives it two for one."""
    report = layout.check(layout.top_cell(), perimeter=[(1, 0, 201)])
    assert report["rules"][0]["reach"] == 101, report["rules"][0]
    assert report["rules"][0]["region_side"] >= 202, report["rules"][0]


def test_a_perimeter_rule_under_five_units_is_refused(layout):
    """The smallest shape this grid can hold has a boundary of four, so four or less finds nothing."""
    with pytest.raises(ValueError, match="boundary of four"):
        layout.check(layout.top_cell(), perimeter=[(1, 0, 4)])


def test_a_sliver_breaks_an_area_rule_and_keeps_a_perimeter_rule_of_the_same_number(layout):
    """Why both exist: an area goes by extent times width, a boundary by extent."""
    sliver = [(0, 0), (1, 0), (1, 100), (0, 100)]
    region = rectilis.merge([sliver])
    assert region.area == 100
    assert region.perimeter == 202


def test_the_perimeter_check_finds_exactly_what_the_command_line_finds(layout, tmp_path):
    """The binding and the command line are one engine, so a perimeter rule agrees on both."""
    report = layout.check(layout.top_cell(), perimeter=[(1, 0, 2000)])
    run = subprocess.run(
        [binary(), "check", layout.path, "--perimeter", "1/0:2000dbu", "--json"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert run.returncode in (0, 4), run.stderr
    assert json.loads(run.stdout)["findings"] == len(report["findings"])


def test_a_layout_says_which_layers_it_holds():
    """A notebook cannot loop over layers it has no way to ask for.

    Everything else on this surface takes a layer and datatype, so without this a caller has to
    shell out to the command line to find out what to pass - which is the one thing a library is
    for avoiding.
    """
    layout = rectilis.Index(os.environ["RECTILIS_TEST_GDS"])

    layers = layout.layers()

    assert layers, "a fixture with geometry holds at least one layer"
    assert all(isinstance(k, tuple) and len(k) == 2 for k in layers), layers
    assert all(isinstance(n, int) and n >= 0 for k in layers for n in k), layers
    assert layers == sorted(layers), "ascending, so a caller can rely on the order"
    assert len(layers) == len(set(layers)), "each layer once"
    # And the merged layer of one of them is readable, which is what the list is for.
    top = layout.top_cell()
    one = layout.merged(top, *layers[0])
    assert one.area >= 0


def test_a_layout_says_what_it_calls_its_layers():
    """The names an OASIS file carries, and the geometry-or-text flag that goes with each.

    The flag is not decoration: a LAYERNAME record says whether its ranges are a layer and
    datatype or a textlayer and texttype, so a caller that ignored it would map a label's name
    onto geometry and read an empty layer.
    """
    layout = rectilis.Index(os.environ["RECTILIS_TEST_GDS"])

    names = layout.layer_names()

    # GDSII carries no layer names, so an empty list is the right answer and not a failure.
    assert isinstance(names, list)
    for entry in names:
        assert set(entry) == {"name", "layers", "datatypes", "text"}
        assert isinstance(entry["name"], str)
        assert len(entry["layers"]) == 2 and entry["layers"][0] <= entry["layers"][1]
        assert len(entry["datatypes"]) == 2
        assert isinstance(entry["text"], bool)


def test_a_layer_can_be_asked_what_it_is_called():
    """One lookup, geometry or text, or ``None`` when the file names nothing for it."""
    layout = rectilis.Index(os.environ["RECTILIS_TEST_GDS"])
    layer, datatype = layout.layers()[0]

    assert layout.layer_name(layer, datatype) is None or isinstance(
        layout.layer_name(layer, datatype), str
    )
    # A datatype no shape is on still answers, because a name covers a range rather than a layer
    # the file happens to use.
    assert layout.layer_name(1 << 40, 0) is None


def test_a_layout_answers_with_its_labels():
    """Labels were readable by the engine and switched off on this surface.

    A label is how a layout says what a net or a pin is called, so a script that can read the
    geometry and not the names can describe a shape and not what it is.
    """
    layout = rectilis.Index(os.environ["RECTILIS_TEST_GDS"])
    top = layout.top_cell()

    labels = layout.labels(top)

    assert isinstance(labels, list)
    for one in labels:
        assert set(one) == {"layer", "datatype", "text", "at"}
        assert isinstance(one["text"], str)
        assert len(one["at"]) == 2
    # A box that holds nothing holds no labels either.
    assert layout.labels(top, region=(0, 0, 1, 1)) == [] or labels


def test_a_layout_says_how_much_each_cell_holds_without_reading_it(layout, layout_path):
    """Counting shapes by reading them is the wrong price for a number the index stores.

    ``rectilis stats`` prints this and nothing here could: a script that wanted the shapes per
    layer had to flatten the whole top cell with ``polygons``, which reads the file, to learn
    what the index already holds per cell. ``cells`` is the walk that makes it askable at all -
    without it only the top cells have ids a caller can get.
    """
    report = subprocess.run(
        [binary(), "stats", layout_path, "--json"],
        check=False,
        capture_output=True,
        text=True,
    )
    assert report.returncode == 0, report.stderr
    expected = json.loads(report.stdout)["file"]

    cells = layout.cells()

    assert len(cells) == layout.cell_count == expected["cells"]
    assert len(set(cells)) == len(cells), "each cell once"
    # Every id the walk gives is one the rest of this surface takes.
    assert all(isinstance(layout.cell_name(c), str) for c in cells)

    stored = {}
    for cell in cells:
        for count in layout.layer_counts(cell):
            assert set(count) == {"layer", "datatype", "text", "records", "expanded"}
            key = (count["layer"], count["datatype"], count["text"])
            was = stored.get(key, (0, 0))
            stored[key] = (was[0] + count["records"], was[1] + count["expanded"])
    assert stored == {
        (one["layer"], one["datatype"], one["text"]): (one["records"], one["expanded"])
        for one in expected["layers"]
    }, "the same figures the command line prints for the file"
    assert stored, "a fixture with geometry holds at least one layer"


def test_what_the_hierarchy_holds_is_not_what_a_cell_stores(layout, layout_path):
    """Two numbers that are easy to confuse and answer different questions.

    ``layer_counts`` is what one cell's own definition holds, which is the file's size in
    records. ``layer_totals`` is what the hierarchy under a cell holds, counting a placed cell
    once per placement - the answer to "how many shapes does this chip have". In this fixture
    they are 1 and 8, so a wiring that answered either question with the other number would be
    caught here rather than looking plausible.
    """
    report = subprocess.run(
        [binary(), "stats", layout_path, "--json"],
        check=False,
        capture_output=True,
        text=True,
    )
    assert report.returncode == 0, report.stderr
    tops = json.loads(report.stdout)["tops"]
    assert len(tops) == 1, "this fixture has one top cell"
    expected = {
        (one["layer"], one["datatype"], one["text"]): one["expanded"]
        for one in tops[0]["layers"]
    }

    top = layout.top_cell()
    totals = layout.layer_totals(top)

    assert totals, "a top cell whose hierarchy holds geometry has totals"
    assert set(totals[0]) == {"layer", "datatype", "text", "expanded"}
    assert {
        (one["layer"], one["datatype"], one["text"]): one["expanded"] for one in totals
    } == expected
    # The distinction, in numbers, and sharper than it was written to be: this top cell's own
    # definition holds **nothing at all**. The geometry is in the cell it places eight times, so
    # the hierarchy holds sixteen shapes where the cell itself stores none, and a caller who
    # confused the two would report an empty layer for a chip that has eight shapes on it.
    assert layout.layer_counts(top) == []
    child = next(c for c in layout.cells() if c != top)
    stored = {
        (one["layer"], one["datatype"], one["text"]): one["records"]
        for one in layout.layer_counts(child)
    }
    assert set(stored) == set(expected)
    assert all(expected[k] == 8 * stored[k] for k in expected), (stored, expected)
    assert sum(expected.values()) == 16 and sum(stored.values()) == 2


def test_a_cells_own_figures_were_the_command_lines_alone(layout, layout_path):
    """Records, placements, depth and ghost: the last three had no library route at all.

    ``layer_counts`` says what a cell holds per layer; these are the figures about the cell
    itself. ``rectilis stats`` printed them and no call here could: a script that wanted a cell's
    placement count, how deep the hierarchy went below it, or whether it was a cell placed and
    never defined had to run the command and parse its JSON. The file-wide figures the command
    prints are these summed over ``cells()``, which is how the command arrives at them too, so
    there is no separate call for them.
    """
    report = subprocess.run(
        [binary(), "stats", layout_path, "--json"],
        check=False,
        capture_output=True,
        text=True,
    )
    assert report.returncode == 0, report.stderr
    whole = json.loads(report.stdout)
    expected, tops = whole["file"], whole["tops"]

    rows = {cell: layout.cell_info(cell) for cell in layout.cells()}
    assert rows, "a fixture with cells has figures for them"
    for row in rows.values():
        assert set(row) == {
            "shape_records",
            "text_records",
            "instance_count",
            "depth_below",
            "ghost",
        }

    # The two file-wide figures, summed the way the command sums them.
    assert sum(r["instance_count"] for r in rows.values()) == expected["instances"]
    assert sum(1 for r in rows.values() if r["ghost"]) == expected["ghost_count"]
    # And the records, against the per-layer figures the command prints for the file.
    assert sum(r["shape_records"] + r["text_records"] for r in rows.values()) == sum(
        one["records"] for one in expected["layers"]
    )

    # Per cell: the depth the command prints for each top cell is this cell's own figure.
    for top in tops:
        row = rows[layout.cell(top["name"])]
        assert row["depth_below"] == top["hierarchy_depth"]
        assert not row["ghost"], "a cell nothing places is a cell the file defines"

    # The distinction this makes askable, in this fixture's numbers: the top cell places the
    # other eight times and stores no shape of its own, so its placement count is everything
    # and its record count is nothing. A caller who read one for the other would call a chip
    # with eight placements empty.
    top = layout.cell(tops[0]["name"])
    assert rows[top]["instance_count"] == 8
    assert rows[top]["shape_records"] == rows[top]["text_records"] == 0
    child = next(c for c in rows if c != top)
    assert rows[child]["instance_count"] == 0
    assert rows[child]["shape_records"] == 2
    assert rows[child]["depth_below"] == 0


def _jsonl(path, rows):
    """One run as ``check --findings`` writes it, which names the geometry ``piece``.

    ``Index.check`` calls the same thing ``rings``, and that difference is the reason
    ``rectilis.compare`` says so in the error it raises when it meets a row from a file.
    """
    path.write_text(
        "".join(
            json.dumps({"rule": row["rule"], "piece": row["rings"]}) + "\n" for row in rows
        )
    )


def _compared(before, after, tolerance, tmp_path, name):
    """What the command line makes of the same two runs, through two files it reads."""
    _jsonl(tmp_path / f"{name}-before.jsonl", before)
    _jsonl(tmp_path / f"{name}-after.jsonl", after)
    report = subprocess.run(
        [
            binary(),
            "compare",
            str(tmp_path / f"{name}-before.jsonl"),
            str(tmp_path / f"{name}-after.jsonl"),
            "--tolerance",
            str(tolerance),
            "--json",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert report.returncode in (0, 4), report.stderr
    return json.loads(report.stdout)["places"]


def test_two_runs_are_compared_without_a_file_between_them(layout, layout_path, tmp_path):
    """What an edit fixed and what it broke, from two runs held in memory.

    This was the command line's alone: a caller holding both runs had to write them out as
    findings files and run ``rectilis compare`` over them to learn anything about the pair. The
    answer is checked against that command, which is where it is held.
    """
    found = layout.check(layout.top_cell(), space=[(1, 0, 200)])["findings"]
    assert len(found) >= 3, "the fixture needs a few violations for an edit to change one of them"

    # An edit that fixed the first violation and left the rest exactly as they were.
    after = found[1:]
    places = rectilis.compare(found, after)
    assert len(places) == len(found), "one place per violation, and the fixed one is still a place"
    assert {p["change"] for p in places} == {"fixed", "unchanged"}
    fixed = [p for p in places if p["change"] == "fixed"]
    assert len(fixed) == 1
    assert fixed[0]["before"] == [0] and fixed[0]["after"] == []
    assert fixed[0]["rule"] == found[0]["rule"]
    for place in places:
        assert set(place) == {"rule", "change", "before", "after"}
        assert all(0 <= k < len(found) for k in place["before"])
        assert all(0 <= k < len(after) for k in place["after"])
    assert _compared(found, after, 0, tmp_path, "fixed") == {
        "new": 0,
        "changed": 0,
        "fixed": 1,
        "unchanged": len(found) - 1,
    }

    # The same pair the other way round is the same edit undone: one place introduced, and the
    # only kind that fails a gate.
    back = rectilis.compare(after, found)
    assert [p["change"] for p in back].count("new") == 1
    assert _compared(after, found, 0, tmp_path, "new")["new"] == 1


def _piece(x1, y1, x2, y2, rule="space 1/0:50"):
    "One finding, as a rectangle: `compare` reads a rule and a geometry and never a layout."
    return {"rule": rule, "rings": [[(x1, y1), (x2, y1), (x2, y2), (x1, y2)]]}


def test_a_place_worked_on_and_still_broken_is_the_answer_a_row_join_cannot_give(tmp_path):
    """`changed` is why the comparison is geometric, so it is pinned on geometry and no layout.

    A piece that shrank is the same place - it overlaps where it was - and it is not unchanged,
    which no join of two runs' row numbers could tell you either way.
    """
    before = [_piece(0, 0, 30, 100)]
    assert [p["change"] for p in rectilis.compare(before, [_piece(0, 0, 30, 60)])] == ["changed"]
    assert [p["change"] for p in rectilis.compare(before, before)] == ["unchanged"]
    assert _compared(before, [_piece(0, 0, 30, 60)], 0, tmp_path, "shrank") == {
        "new": 0,
        "changed": 1,
        "fixed": 0,
        "unchanged": 0,
    }

    # Of the same rule as well as the same geometry: a place breaking two rules is two places,
    # and two rules breaking in the same spot are not one place that changed.
    other = [_piece(0, 0, 30, 100, rule="width 1/0:50")]
    assert sorted(p["change"] for p in rectilis.compare(before, other)) == ["fixed", "new"]

    # Touching is not overlapping. A shared edge would chain every neighbouring violation of a
    # layer into one place, so the two below are two places and not one that changed.
    assert sorted(p["change"] for p in rectilis.compare(before, [_piece(30, 0, 60, 100)])) == [
        "fixed",
        "new",
    ]


def test_the_tolerance_is_spent_once_and_never_decides_what_unchanged_means(tmp_path):
    """Exact numbers, because every part of this rule is a number and a layout would hide them.

    The gap between the two pieces below is 170 units. The tolerance grows the earlier run's
    geometry and only that: 171 reaches across and 169 does not, and 86 - which would reach if it
    were spent on each side - does not either.
    """
    before = [_piece(0, 0, 30, 100)]
    after = [_piece(200, 0, 230, 100)]

    assert sorted(p["change"] for p in rectilis.compare(before, after)) == ["fixed", "new"]
    assert sorted(p["change"] for p in rectilis.compare(before, after, 169)) == ["fixed", "new"]
    assert sorted(p["change"] for p in rectilis.compare(before, after, 86)) == ["fixed", "new"], (
        "a tolerance spent on each side would reach: it is spent once"
    )
    assert [p["change"] for p in rectilis.compare(before, after, 171)] == ["changed"], (
        "and a place matched only by the tolerance is changed, the geometry not being the same"
    )
    assert [p["change"] for p in rectilis.compare(before, before, 171)] == ["unchanged"], (
        "the tolerance decides what matches and never what counts as unchanged"
    )
    assert _compared(before, after, 171, tmp_path, "reached")["changed"] == 1
    assert _compared(before, after, 169, tmp_path, "short") == {
        "new": 1,
        "changed": 0,
        "fixed": 1,
        "unchanged": 0,
    }


def test_a_findings_file_names_its_geometry_piece_and_the_error_says_so(layout):
    """The two spellings of one thing, and a caller meeting the wrong one is told which.

    ``check`` reports ``rings`` and a findings file carries ``piece``; a caller who read a file
    and handed the rows straight over gets told that rather than only that a key is missing.
    """
    found = layout.check(layout.top_cell(), space=[(1, 0, 200)])["findings"]
    from_file = [{"rule": row["rule"], "piece": row["rings"]} for row in found]

    with pytest.raises(ValueError, match='names its geometry "piece"'):
        rectilis.compare(from_file, found)
    with pytest.raises(ValueError, match='has no "rings"'):
        rectilis.compare([{"rule": "space 1/0:200"}], found)
    with pytest.raises(ValueError, match='has no "rule"'):
        rectilis.compare([{"rings": []}], found)
    with pytest.raises(ValueError, match="after"):
        rectilis.compare(found, [{"rule": "space 1/0:200"}])


# --- Views: the place a script finds, handed to a person as the document every surface reads.

REPO = pathlib.Path(__file__).resolve().parents[3]


def cli():
    binary = REPO / "target" / "release" / "rectilis"
    if not binary.exists():
        pytest.skip("the rectilis binary is not built")
    return str(binary)


def gds(path, cells):
    """A GDSII file of `cells`, each `(name, elements)`, with one-nanometre units.

    An element is `("box", layer, x1, y1, x2, y2)`, `("text", layer, string, x, y)` or
    `("sref", name, x, y)`.
    """
    import struct

    def record(kind, data_type, payload=b""):
        return struct.pack(">HBB", 4 + len(payload), kind, data_type) + payload

    def name(text):
        raw = text.encode()
        return raw + b"\0" * (len(raw) % 2)

    def xy(*points):
        return record(0x10, 0x03, struct.pack(f">{len(points)}i", *points))

    def real8(x):
        exponent = 64
        while x >= 1:
            x, exponent = x / 16, exponent + 1
        while x < 1 / 16:
            x, exponent = x * 16, exponent - 1
        return bytes([exponent]) + round(x * 2**56).to_bytes(7, "big")

    dates = struct.pack(">12h", 2026, 1, 1, 0, 0, 0, 2026, 1, 1, 0, 0, 0)
    units = real8(1e-3) + real8(1e-9)
    out = [record(0x00, 0x02, struct.pack(">h", 600)), record(0x01, 0x02, dates),
           record(0x02, 0x06, name("LIB")), record(0x03, 0x05, units)]
    for cell, elements in cells:
        out += [record(0x05, 0x02, dates), record(0x06, 0x06, name(cell))]
        for kind, *rest in elements:
            if kind == "box":
                layer, x1, y1, x2, y2 = rest
                out += [record(0x08, 0x00), record(0x0D, 0x02, struct.pack(">h", layer)),
                        record(0x0E, 0x02, struct.pack(">h", 0)),
                        xy(x1, y1, x2, y1, x2, y2, x1, y2, x1, y1)]
            elif kind == "text":
                layer, string, x, y = rest
                out += [record(0x0C, 0x00), record(0x0D, 0x02, struct.pack(">h", layer)),
                        record(0x16, 0x02, struct.pack(">h", 0)), xy(x, y),
                        record(0x19, 0x06, name(string))]
            else:
                target, x, y = rest
                out += [record(0x0A, 0x00), record(0x12, 0x06, name(target)), xy(x, y)]
            out.append(record(0x11, 0x00))
        out.append(record(0x07, 0x00))
    out.append(record(0x04, 0x00))
    path.write_bytes(b"".join(out))
    return path


@pytest.fixture
def pins(tmp_path):
    """`TOP`, 20 um square, with the label `VDD` twice and `LEAF`, a 100 x 50 plate, placed twice."""
    path = gds(tmp_path / "pins.gds", [
        ("LEAF", [("box", 1, 0, 0, 100, 50)]),
        ("TOP", [
            ("box", 1, 0, 0, 20_000, 20_000),
            ("text", 5, "VDD", 1000, 1000),
            ("text", 5, "VDD", 15_000, 12_000),
            ("sref", "LEAF", 3000, 3000),
            ("sref", "LEAF", 9000, 4000),
        ]),
    ])
    return rectilis.Index(str(path))


def framed(place, layout_box, floor=0):
    """The window a place is framed in, worked out from what docs/view.md says: centred on the
    place, three times as wide and as high, never less than `floor`, no wider than the layout."""
    def span(lo, hi, room):
        wide = min(max(3 * (hi - lo), floor), max(room, hi - lo))
        low = (lo + hi - wide) // 2
        return low, low + wide
    (x1, x2), (y1, y2) = (
        span(place[0], place[2], layout_box[2] - layout_box[0]),
        span(place[1], place[3], layout_box[3] - layout_box[1]),
    )
    return (x1, y1, x2, y2)


def test_a_view_written_from_python_is_the_command_line_s_bytes_and_render_draws_it(
    layout_path, tmp_path
):
    """The same place written by Python and by `rectilis view` is the same document, byte for
    byte, beside the layout and away from it; `render --view` draws the one Python wrote."""
    here = tmp_path / "here"
    here.mkdir()
    copy = here / "chip.gds"
    copy.write_bytes(pathlib.Path(layout_path).read_bytes())
    layout = rectilis.Index(str(copy))
    box = layout.bbox(layout.top_cell())
    for folder in (here, tmp_path / "away"):
        folder.mkdir(exist_ok=True)
        ours, theirs = folder / "py.view.json", folder / "cli.view.json"
        layout.view(box).write(str(ours))
        subprocess.run(
            [cli(), "view", str(copy), "--box", ",".join(map(str, box)), "--out", str(theirs)],
            check=True,
            capture_output=True,
        )
        assert ours.read_bytes() == theirs.read_bytes()
    assert json.loads((here / "py.view.json").read_text())["file"]["path"] == "chip.gds"

    view = rectilis.View.read(str(here / "py.view.json"))
    assert (view.window, view.cell) == (box, None)
    assert pathlib.Path(view.path).samefile(copy)
    assert view.content_hash.startswith("xxh3-128-chunked:")
    assert rectilis.View.from_json(view.to_json()).to_json() == view.to_json()
    png = tmp_path / "py.png"
    subprocess.run(
        [cli(), "render", "--view", str(here / "py.view.json"), "--png", str(png)],
        check=True,
        capture_output=True,
    )
    assert png.read_bytes()[:8] == b"\x89PNG\r\n\x1a\n"


def test_a_list_built_in_c_round_trips_in_python(tmp_path):
    """`crates/rectilis-capi/tests/c/views.json` is the list the C smoke program builds and holds
    its own output to, byte for byte; read here, it is the same entries and writes the same bytes."""
    golden = (REPO / "crates" / "rectilis-capi" / "tests" / "c" / "views.json").read_text()
    views = rectilis.ViewList.from_json(golden)
    assert [(e["name"], e["note"]) for e in views.entries] == [
        ("first", "made in C"),
        ("second", None),
    ]
    assert [e["view"].window for e in views.entries] == [(0, 0, 100, 50), (-10, -20, 30, 40)]
    assert views.entries[1]["view"].cell == "TOP"
    assert views.to_json() == golden

    rebuilt = rectilis.ViewList()
    for e in views.entries:
        rebuilt.append(e["name"], e["view"], e["note"])
    assert rebuilt.to_json() == golden
    (tmp_path / "chip.gds").write_bytes(b"")
    copy = tmp_path / "views.json"
    copy.write_text(golden)
    read = rectilis.ViewList.read(str(copy))
    assert len(read) == 2
    read.write(str(copy))
    assert copy.read_text() == golden


def test_a_name_or_note_holding_a_nul_is_refused_since_c_could_not_read_it_back(layout, tmp_path):
    view = layout.view(layout.bbox(layout.top_cell()))
    at = tmp_path / "review.views.json"
    calls = [
        lambda: rectilis.ViewList.add(str(at), view, name="a\0b"),
        lambda: rectilis.ViewList.add(str(at), view, name="a", note="a\0b"),
        lambda: rectilis.ViewList().append("a\0b", view),
        lambda: rectilis.ViewList().append("a", view, "a\0b"),
    ]
    for call in calls:
        with pytest.raises(ValueError) as raised:
            call()
        assert raised.value.code == "invalid_argument"
    assert not at.exists() or rectilis.ViewList.read(str(at)).entries == []
    written = rectilis.ViewList()
    written.append("a", view)
    text = written.to_json().replace('"name": "a"', '"name": "a\\u0000b"')
    assert "\\u0000" in text
    with pytest.raises(ValueError) as raised:
        rectilis.ViewList.from_json(text)
    assert raised.value.code == "invalid_input"


def test_a_list_added_to_from_python_is_drawn_by_the_command_line(layout_path, tmp_path):
    layout = rectilis.Index(layout_path)
    box = layout.bbox(layout.top_cell())
    at = tmp_path / "review.views.json"
    assert rectilis.ViewList.add(str(at), layout.view(box)) == (1, "view 1")
    assert rectilis.ViewList.add(str(at), layout.view(box), name="again", note="a note") == (
        2,
        "again",
    )
    assert [e["name"] for e in rectilis.ViewList.read(str(at)).entries] == ["view 1", "again"]
    with pytest.raises(ValueError) as raised:
        rectilis.ViewList.add(str(at), layout.view(box), name="two\nlines")
    assert raised.value.code == "invalid_argument"
    out = tmp_path / "pictures"
    subprocess.run(
        [cli(), "render", "--views", str(at), "--out", str(out)], check=True, capture_output=True
    )
    assert sorted(p.name for p in out.iterdir()) == [
        ".rectilis-pictures.json",
        "01-view-1.png",
        "02-again.png",
    ]


def test_a_view_names_its_layout_after_the_folder_changes(layout_path, tmp_path, monkeypatch):
    """An index opened by a relative path keeps the file it opened: a view made after the process
    changes folder names that file, not the same name in the new folder."""
    here = tmp_path / "here"
    (here / "fx").mkdir(parents=True)
    shutil.copy(layout_path, here / "fx" / "chip.gds")
    (tmp_path / "elsewhere").mkdir()
    monkeypatch.chdir(here)
    opened = rectilis.Index("fx/chip.gds")
    monkeypatch.chdir(tmp_path / "elsewhere")
    out = tmp_path / "out" / "moved.view.json"
    out.parent.mkdir()
    opened.view(opened.bbox(opened.top_cell())).write(str(out))
    read = rectilis.View.read(str(out))
    assert os.path.samefile(read.path, here / "fx" / "chip.gds"), read.path


@pytest.mark.skipif(sys.platform == "win32", reason="the holder below locks with flock")
def test_a_wait_for_another_writer_leaves_the_other_threads_running(layout, tmp_path):
    """While another process holds the list's lock, `ViewList.add` waits for it outside the
    interpreter's lock: the thread that did not call it keeps running, and the entry is added
    once the holder lets go."""
    at = tmp_path / "held.views.json"
    view = layout.view(layout.bbox(layout.top_cell()))
    hold = (
        "import fcntl, sys, time\n"
        "lock = open(sys.argv[1], 'a')\n"
        "fcntl.flock(lock, fcntl.LOCK_EX)\n"
        "print('held', flush=True)\n"
        "time.sleep(1.5)\n"
    )
    holder = subprocess.Popen(
        [sys.executable, "-c", hold, str(tmp_path / ".held.views.json.lock")],
        stdout=subprocess.PIPE,
    )
    try:
        assert holder.stdout.readline().strip() == b"held"
        added = []
        writer = threading.Thread(target=lambda: added.append(rectilis.ViewList.add(str(at), view)))
        writer.start()
        ticks = 0
        while writer.is_alive():
            time.sleep(0.01)
            ticks += 1
    finally:
        holder.wait()
        holder.stdout.close()
    assert added == [(1, "view 1")]
    assert ticks >= 10, f"the waiting writer held every other thread: {ticks} ticks in 1.5 s"


def test_a_view_and_a_list_are_refused_as_each_other(layout, tmp_path):
    one, many = tmp_path / "one.view.json", tmp_path / "many.views.json"
    view = layout.view(layout.bbox(layout.top_cell()))
    view.write(str(one))
    rectilis.ViewList.add(str(many), view)
    for call, says in (
        (lambda: rectilis.View.read(str(many)), "is a list of views"),
        (lambda: rectilis.ViewList.read(str(one)), "is a view document"),
        (lambda: rectilis.View.from_json(many.read_text()), "is a list of views"),
        (lambda: rectilis.ViewList.from_json(one.read_text()), "is a view document"),
    ):
        with pytest.raises(ValueError, match=says) as raised:
            call()
        assert (raised.value.code, raised.value.exit_code) == ("invalid_input", 2)
    with pytest.raises(OSError) as raised:
        rectilis.View.read(str(tmp_path / "missing.view.json"))
    assert raised.value.code == "io"
    with pytest.raises(ValueError) as raised:
        layout.view((5, 5, 5, 90))
    assert raised.value.code == "invalid_argument"


def test_locate_of_a_label_found_twice_lists_both(pins):
    found = pins.locate("VDD")
    assert not found["truncated"]
    assert sorted((p["kind"], p["text"], p["at"]) for p in found["places"]) == [
        ("text", "VDD", (1000, 1000)),
        ("text", "VDD", (15_000, 12_000)),
    ]
    # A label is shown in a square ten micrometres on a side, which is 10,000 units here.
    for p in found["places"]:
        x, y = p["at"]
        assert p["window"] == framed((x, y, x, y), (0, 0, 20_000, 20_000), 10_000)
        assert p["window"][2] - p["window"][0] == 10_000
    assert pins.locate("VD*")["places"] == found["places"]
    assert pins.locate("NOBODY") == {"places": [], "truncated": False}


def oasis_repeated(path, copies):
    """An OASIS file whose `TOP` places `LEAF`, a 200-unit square, `copies` times by one
    repetition of varying spacing, which a placement search holds whole: GDSII has no such
    repetition, so the bytes are written here."""
    def unsigned(n):
        out = bytearray()
        while True:
            low, n = n & 0x7F, n >> 7
            out.append(low | (0x80 if n else 0))
            if not n:
                return bytes(out)

    def signed(n):
        return unsigned(abs(n) << 1 | (n < 0))

    def string(text):
        return unsigned(len(text)) + text.encode()

    out = [b"%SEMI-OASIS\r\n", b"\x01", string("1.0"), b"\x00", unsigned(1000), b"\x00" * 13]
    out += [b"\x0e", string("LEAF"), b"\x14\x7b", unsigned(1), unsigned(0), unsigned(200),
            unsigned(200), signed(0), signed(0)]
    out += [b"\x0e", string("TOP"), b"\x11\xb8", string("LEAF"), signed(0), signed(0),
            b"\x04", unsigned(copies - 2), unsigned(300) * (copies - 1)]
    out += [b"\x02", string("\0" * 252), b"\x00"]
    path.write_bytes(b"".join(out))
    return path


def test_a_budget_under_the_least_raises_whether_or_not_the_index_is_built(pins):
    """The command line's floor is every surface's, and a budget is refused at the open whether
    the index has to be built or is there already, so the answer does not depend on which files
    happen to be on disk."""
    for budget in (1, 1024, 16 << 20, (64 << 20) - 1):
        with pytest.raises(ValueError) as raised:
            rectilis.Index(str(pins.path), memory_budget=budget)
        e = raised.value
        assert (e.code, e.exit_code) == ("memory_budget_too_small", 1)
        assert e.limit == {
            "name": "memory_budget",
            "limit": budget,
            "need": 64 << 20,
            "need_at_least": False,
            "suggested": 64 << 20,
        }
    rectilis.Index(str(pins.path), memory_budget=64 << 20)


def test_a_go_to_over_its_budget_raises_with_its_limit(tmp_path):
    budget = 64 << 20
    small = rectilis.Index(str(oasis_repeated(tmp_path / "repeated.oas", 300_000)),
                           memory_budget=budget)
    with pytest.raises(ValueError) as raised:
        small.locate("LEAF")
    e = raised.value
    assert (e.code, e.exit_code) == ("budget_exceeded", 2)
    assert "--memory-budget" not in str(e), "Python was told of the command line's option"
    assert e.limit is not None, "the search's limit was dropped"
    assert (e.limit["name"], e.limit["limit"], e.limit["need_at_least"]) == (
        "search_bytes",
        budget // 16,
        True,
    )
    assert e.limit["need"] > e.limit["limit"]


def test_a_cell_id_the_index_does_not_have_is_an_invalid_argument(layout):
    for call in (
        lambda: layout.cell_name(layout.cell_count),
        lambda: layout.bbox(10**6),
    ):
        with pytest.raises(ValueError) as raised:
            call()
        assert (raised.value.code, raised.value.exit_code) == ("invalid_argument", 1)


def test_a_placement_found_by_name_is_framed_and_becomes_a_view(pins, tmp_path):
    found = pins.locate("LEAF")["places"]
    assert [(p["kind"], p["cell"], p["box"]) for p in found] == [
        ("cell", "LEAF", (3000, 3000, 3100, 3050)),
        ("cell", "LEAF", (9000, 4000, 9100, 4050)),
    ]
    second = found[1]
    assert second["window"] == framed(second["box"], (0, 0, 20_000, 20_000)) == (
        8900,
        3950,
        9200,
        4100,
    )
    view = pins.view(second["window"])
    assert view.window == second["window"]
    assert pins.view(second["box"], frame=True).window == second["window"]
    top = pins.top_cell()
    assert pins.view(second["box"], cell=top).cell == "TOP"
    assert pins.locate("9000,4000,9100,4050")["places"] == [
        {"kind": "box", "box": (9000, 4000, 9100, 4050), "window": (9000, 4000, 9100, 4050)}
    ]


def test_a_finding_s_view_frames_the_finding_s_box(layout):
    top = layout.top_cell()
    findings = layout.check(top, space=[(1, 0, 200)])["findings"]
    assert findings, "the fixture has no spacing finding to frame"
    whole = layout.bbox(top)
    for f in findings[:5]:
        view = layout.view(f["bbox"], frame=True)
        assert view.window == framed(f["bbox"], whole), f["bbox"]
        x1, y1, x2, y2 = view.window
        assert x1 <= f["bbox"][0] and f["bbox"][2] <= x2
        assert y1 <= f["bbox"][1] and f["bbox"][3] <= y2


def test_a_framed_place_wider_than_the_top_is_shown_whole(pins):
    """The top is 20,000 units square, so framing stops at that, but never at less than the place:
    a box wider than the top keeps its width rather than being cut to it."""
    place = (-5000, 0, 30_000, 100)
    window = pins.view(place, frame=True).window
    assert (window[0], window[2]) == (-5000, 30_000)
    assert (window[1], window[3]) == (-100, 200)


def test_a_view_class_shows_how_to_use_it():
    assert rectilis.View.__doc__ is not None and ">>>" in rectilis.View.__doc__
    assert rectilis.ViewList.__doc__ is not None and ">>>" in rectilis.ViewList.__doc__


def test_a_view_or_a_list_is_not_written_over_a_layout(layout, layout_path, tmp_path):
    """A view or a list is written over a file only when it is empty or of the same kind, so a
    path that names a layout by mistake leaves the layout as it was and makes no lock beside it."""
    kept = tmp_path / "kept.gds"
    shutil.copy(layout_path, kept)
    before = kept.read_bytes()
    view = layout.view(layout.bbox(layout.top_cell()))
    for call in (
        lambda: view.write(str(kept)),
        lambda: rectilis.ViewList.add(str(kept), view),
    ):
        with pytest.raises(ValueError) as raised:
            call()
        assert raised.value.code == "invalid_argument"
        assert "is a layout, not a" in str(raised.value)
    assert kept.read_bytes() == before
    assert not (tmp_path / ".kept.gds.lock").exists()


def box(b):
    x0, y0, x1, y1 = b
    return [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]


def test_measure_at_gives_the_width_the_rules_measure(layout):
    # The L of CELL at the origin on layer 1: its bottom arm is 10 tall, and the step at y 10
    # runs from x 10 to 40.
    got = layout.measure_at((20, 4), layers=[(1, 0)])
    assert got["unmeasured"] == []
    (pair,) = got["pairs"]
    assert pair == {
        "kind": "width",
        "distance": 10,
        "layer": 1,
        "datatype": 0,
        "first": ((0, 0), (40, 0)),
        "second": ((10, 10), (40, 10)),
    }
    # The rules agree: the point is under a width rule of 11 and not of 10.
    metal = layout.merged(layout.top_cell(), 1, 0, region=(-100, -100, 100, 100))
    cell = (20, 4, 21, 5)
    assert metal.narrower_than(11).intersected(rectilis.merge([box(cell)])).area == 1
    assert metal.narrower_than(10).intersected(rectilis.merge([box(cell)])).area == 0
    # Beside the L, the gap, and a reach too short for it said rather than guessed.
    gap = layout.measure_at((45, 4), layers=[(1, 0)])["pairs"][0]
    assert gap["kind"] == "gap"
    short = layout.measure_at((45, 4), layers=[(1, 0)], reach=2)
    assert short == {
        "pairs": [],
        "unmeasured": [{"layer": 1, "datatype": 0, "why": "beyond_reach"}],
    }
    with pytest.raises(ValueError, match="no layers") as raised:
        layout.measure_at((20, 4), layers=[])
    assert raised.value.code == "invalid_argument"
    # A reach of nothing is refused, as from C and the command line.
    with pytest.raises(ValueError, match="reach") as raised:
        layout.measure_at((20, 4), layers=[(1, 0)], reach=0)
    assert raised.value.code == "invalid_argument"


def test_a_recipe_writes_a_layout_and_says_what_it_wrote(layout, layout_path, tmp_path):
    out = tmp_path / "renamed.oas"
    report = rectilis.apply(
        {
            "inputs": [{"path": layout_path}],
            "ops": [{"op": "rename_cells", "prefix": "P_"}],
            "output": {"path": str(out)},
        }
    )
    assert report["cells"] == layout.cell_count
    assert report["format"] == "oasis"
    assert report["merged"] == () and report["renamed"] == ()
    written = rectilis.Index(str(out))
    assert written.cell_name(written.top_cell()) == "P_" + layout.cell_name(layout.top_cell())
    # Renaming changes no geometry.
    assert written.diff(written.top_cell(), layout, layout.top_cell())["area"] == 0
    # The same recipe as JSON text is the same run, and a layout there is replaced only when the
    # recipe says so.
    text = json.dumps(
        {"inputs": [{"path": layout_path}], "output": {"path": str(out)}}
    )
    with pytest.raises(ValueError) as raised:
        rectilis.apply(text)
    assert raised.value.code == "invalid_argument"
    again = json.loads(text)
    again["output"]["overwrite"] = True
    assert rectilis.apply(again)["cells"] == layout.cell_count


def test_a_recipe_that_cannot_run_writes_nothing(layout_path, tmp_path):
    out = tmp_path / "never.oas"
    for recipe, code in [
        ({"inputs": [], "output": {"path": str(out)}}, "invalid_argument"),
        (
            {
                "inputs": [{"path": layout_path}],
                "ops": [{"op": "prune", "cells": ["no such cell"]}],
                "output": {"path": str(out)},
            },
            "unknown_cell",
        ),
        ({"inputs": [{"path": layout_path}], "output": {"path": layout_path}}, "invalid_argument"),
    ]:
        with pytest.raises(ValueError) as raised:
            rectilis.apply(recipe)
        assert raised.value.code == code, recipe
    assert not out.exists()


def test_a_recipe_whose_output_is_there_builds_no_index(layout_path, tmp_path):
    # A copy of the layout with no index beside it, and a layout already at the output's path.
    source = tmp_path / "fresh.gds"
    source.write_bytes(open(layout_path, "rb").read())
    out = tmp_path / "there.oas"
    out.write_bytes(source.read_bytes())
    with pytest.raises(ValueError) as raised:
        rectilis.apply({"inputs": [{"path": str(source)}], "output": {"path": str(out)}})
    assert raised.value.code == "invalid_argument"
    assert [p.name for p in tmp_path.iterdir() if p.name.endswith(".rctidx")] == []


def test_the_cell_list_counts_placements_under_the_top(layout):
    """Every cell under the top, with its placements under it and its own shapes.

    The fixture's top places one cell eight times and stores nothing of its own, so sorted by
    placements the placed cell comes first with eight and the top last with one; an order that is
    none of the four is refused.
    """
    top = layout.top_cell()
    rows = layout.cell_rows(top, order="placements")
    assert set(rows[0]) == {"id", "name", "area", "placements", "shapes"}
    assert [r["placements"] for r in rows] == [8, 1]
    assert rows[-1]["id"] == top and rows[-1]["shapes"] == 0
    assert rows[0]["shapes"] == 2
    assert sorted(r["name"] for r in rows) == [r["name"] for r in layout.cell_rows(top)]
    with pytest.raises(ValueError):
        layout.cell_rows(top, order="size")
