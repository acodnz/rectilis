// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{BoolOp, Point, Polygon, Rect, boolean};
use rectilis_index::findings::spacing;

fn rect_poly(x0: i64, y0: i64, x1: i64, y1: i64) -> Polygon {
    Polygon {
        points: vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ],
    }
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

fn region_of(rects: &[(i64, i64, i64, i64)]) -> rectilis_geom::Region {
    let polys: Vec<Polygon> = rects
        .iter()
        .map(|&(x0, y0, x1, y1)| rect_poly(x0, y0, x1, y1))
        .collect();
    boolean(&polys, &[], BoolOp::Or).expect("a union of rectangles")
}

/// A spacing check reports the gaps in the layout, and not the room the caller left around it.
///
/// The window asked about is not geometry, so a gap against its edge is not a finding: beyond it
/// the gap is as wide as a world this call cannot see. `Region::gaps_narrower_than` reports it
/// anyway, and is right to - it is answering about a region and cannot rule out a violation lying
/// across the edge. A check that produces findings has to do better, and the way this corner of
/// the industry does it is a halo: a border wide enough that a violation is never split, rather
/// than a flag handed to the reader. So the check judges on the window grown by the rule, where
/// the room against the grown edge is exactly the rule and therefore not a violation.
#[test]
fn a_spacing_check_reports_the_gap_in_the_layout_and_not_the_room_around_it() {
    let layout = region_of(&[(0, 0, 100, 100), (130, 0, 230, 100)]);
    // 20 of room above and below the shapes. That is under the rule, so judging the window as if
    // it were geometry would report it, fused to the real gap it abuts.
    let window = rect(0, -20, 230, 120);

    let found = spacing(&layout, "M1.S.1", 50, window).expect("a window well inside the range");

    assert_eq!(found.len(), 1, "one gap, not the room around the shapes");
    assert_eq!(
        found[0].piece[0].as_axis_aligned_rect(),
        Some(rect(100, 0, 130, 100)),
        "the gap itself"
    );
    assert_eq!(found[0].rule, "M1.S.1");
}

/// The halo is what makes a window safe to ask about: a shape outside it still bounds a violation
/// inside it, and the whole violation is reported rather than the part that fell in the window.
///
/// Without the halo this gap would be reported 10 wide instead of 30 - the window edge standing in
/// for the shape that actually bounds it - which is the same defect as the room-around-the-shapes
/// case wearing different clothes. Clipping the answer to the window would not fix it; only
/// reading past the window does.
#[test]
fn a_shape_outside_the_window_still_bounds_the_whole_violation_inside_it() {
    let layout = region_of(&[(0, 0, 220, 100), (250, 0, 350, 100)]);
    // The window ends at 230, in the middle of the 30-wide gap that runs from 220 to 250.
    let window = rect(0, 0, 230, 100);

    let found = spacing(&layout, "M1.S.1", 50, window).expect("a window well inside the range");

    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].piece[0].as_axis_aligned_rect(),
        Some(rect(220, 0, 250, 100)),
        "the whole gap, not the 10 of it that fell inside the window"
    );
}

/// A window that cannot be grown by the rule is refused, rather than judged with a short halo.
///
/// This is the whole value of the halo: it has to be at least as wide as the rule, or the room
/// against the grown edge is under the rule again and the artefact is back - silently, and only
/// near the edge of the coordinate range where nobody looks. A refusal says so; a saturated grow
/// would answer with a number that is not the thing it claims to be.
#[test]
fn a_window_that_cannot_be_grown_by_the_rule_is_refused() {
    let layout = region_of(&[(0, 0, 100, 100)]);
    let window = rect(0, 0, i64::MAX, 100);

    assert_eq!(
        spacing(&layout, "M1.S.1", 50, window),
        None,
        "a halo narrower than the rule would hide a violation against the window edge"
    );
}

/// A violation outside the window is not reported, even though the halo read it.
///
/// The halo widens what is *read*, not what is *asked about*. Without this the answer would grow
/// by a border every time a caller walked a layout in windows, and the same violation would come
/// back from two neighbouring windows.
#[test]
fn a_violation_that_lies_outside_the_window_is_not_reported() {
    // A gap of 30 between the second and third shapes, sitting past the window's right edge but
    // well inside the halo.
    let layout = region_of(&[(0, 0, 100, 100), (300, 0, 400, 100), (430, 0, 530, 100)]);
    let window = rect(0, 0, 230, 100);

    let found = spacing(&layout, "M1.S.1", 50, window).expect("a window well inside the range");

    assert!(
        found.is_empty(),
        "the only gap is outside the window: {found:?}"
    );
}

/// A violation that is not a rectangle is still one finding.
///
/// Everything the engine computes is held as rectangles that tile an area, so a violation the
/// shape of an L arrives as several of them. That is a decomposition and not a count of
/// violations: an engineer reading the report would see one too-narrow channel reported two or
/// three times, with no way to tell that from two or three real ones. The measured side counts say
/// this is ordinary rather than exotic - a diagonal offset bounds a six-sided piece and a channel
/// inside a U an eight-sided one - so the outline, not the rectangle, is what a finding carries.
#[test]
fn a_violation_that_is_not_a_rectangle_is_still_one_finding() {
    // An L of metal with a second shape inside its corner, leaving an L-shaped channel 30 wide
    // against a rule of 50.
    let layout = region_of(&[(0, 0, 200, 30), (0, 0, 30, 200), (60, 60, 200, 200)]);
    let window = rect(0, 0, 200, 200);

    let found = spacing(&layout, "M1.S.1", 50, window).expect("a window well inside the range");

    assert_eq!(
        found.len(),
        1,
        "one channel, not its decomposition: {found:?}"
    );
    assert!(
        found[0].piece[0].as_axis_aligned_rect().is_none(),
        "the channel turns a corner, so no rectangle holds it"
    );
    assert!(
        signed2(&found[0]) > 0,
        "an outer boundary, counter-clockwise"
    );
}

/// A violation with a hole in it does not claim the hole.
///
/// The clearance around an island inside a shape is a ring of area. Its outer boundary is the
/// shape's inner edge and its inner boundary is the island, so a finding that carried only the
/// outer ring would report the island as part of the violation - here by 1,600 database units out
/// of 10,000, which is the kind of overstatement that makes a report's numbers unusable for
/// deciding what to fix first.
#[test]
fn a_violation_with_a_hole_in_it_does_not_claim_the_hole() {
    // A frame with a 100 by 100 hole, and a 40 by 40 island centred in it leaving 30 all round.
    let layout = region_of(&[
        (0, 0, 300, 100),
        (0, 200, 300, 300),
        (0, 100, 100, 200),
        (200, 100, 300, 200),
        (130, 130, 170, 170),
    ]);
    let window = rect(0, 0, 300, 300);

    let found = spacing(&layout, "M1.S.1", 50, window).expect("a window well inside the range");

    assert_eq!(found.len(), 1, "one ring of clearance: {found:?}");
    assert_eq!(
        signed2(&found[0]),
        2 * (100 * 100 - 40 * 40),
        "the clearance, with the island taken off"
    );
}

/// A finding is one JSON object: the rule, and the piece's rings as `[x, y]` pairs.
///
/// The starting vertex of a ring is the engine's business, so the test reads the line back and
/// checks the corners rather than pinning a string, which would fail for a rotation that is the
/// same ring.
#[cfg(feature = "json")]
#[test]
fn a_finding_is_one_json_object_carrying_the_rings_of_its_piece() {
    let layout = region_of(&[(0, 0, 100, 100), (130, 0, 230, 100)]);
    let window = rect(0, -20, 230, 120);

    let found = spacing(&layout, "M1.S.1", 50, window).expect("a window well inside the range");
    let line = serde_json::to_string(&found[0]).expect("a finding serialises");

    assert!(!line.contains('\n'), "one line: {line}");
    let back: serde_json::Value = serde_json::from_str(&line).expect("and reads back");
    assert_eq!(back["rule"], "M1.S.1");
    let rings = back["piece"].as_array().expect("piece is a list of rings");
    assert_eq!(rings.len(), 1, "one ring, no holes: {line}");
    let mut corners: Vec<(i64, i64)> = rings[0]
        .as_array()
        .expect("a ring is a list of points")
        .iter()
        .map(|p| {
            let p = p.as_array().expect("a point is a pair");
            (p[0].as_i64().unwrap(), p[1].as_i64().unwrap())
        })
        .collect();
    corners.sort_unstable();
    assert_eq!(
        corners,
        [(100, 0), (100, 100), (130, 0), (130, 100)],
        "the gap's four corners, in database units"
    );
}

/// What a check writes is what the reader reads back, a hole included, and a line that is not a
/// finding is refused by its number - the second line here, after a blank one that is skipped.
#[cfg(feature = "json")]
#[test]
fn a_findings_file_reads_back_and_a_bad_line_is_named() {
    use rectilis_index::findings::{FileError, read_findings};

    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let ring_of = |pts: &[(i64, i64)]| Polygon {
        points: pts.iter().map(|&(x, y)| Point::new(x, y)).collect(),
    };
    let ring = rectilis_index::findings::Finding::new(
        "ENC",
        vec![
            ring_of(&[(0, 0), (300, 0), (300, 300), (0, 300)]),
            ring_of(&[(100, 100), (100, 200), (200, 200), (200, 100)]),
        ],
    );
    let good = dir.path().join("good.jsonl");
    let line = serde_json::to_string(&ring).unwrap();
    std::fs::write(&good, format!("{line}\n\n{line}\n")).unwrap();
    let back = read_findings(&good).expect("a file the check could have written");
    assert_eq!(back, vec![ring.clone(), ring.clone()]);
    assert_eq!(
        back[0].area().unwrap(),
        300 * 300 - 100 * 100,
        "the hole is kept"
    );

    let bad = dir.path().join("bad.jsonl");
    std::fs::write(&bad, format!("{line}\n\n{{\"rule\": \"ENC\"}}\n")).unwrap();
    match read_findings(&bad) {
        Err(FileError::Line { line, .. }) => assert_eq!(line, 3),
        other => panic!("a refusal of line 3: {other:?}"),
    }
    let refused = read_findings(&bad).unwrap_err();
    assert!(refused.to_string().contains("bad.jsonl:3: "), "{refused}");
    assert_eq!(
        (refused.code().as_str(), refused.code().class().exit_code()),
        ("invalid_findings_line", 1)
    );

    let absent = read_findings(&dir.path().join("absent.jsonl")).unwrap_err();
    assert!(matches!(absent, FileError::Io { .. }));
    assert_eq!(
        (absent.code().as_str(), absent.code().class().exit_code()),
        ("io", 3)
    );
}

// ---------------------------------------------------------------------------------------
// The walk over an index.
// ---------------------------------------------------------------------------------------

/// One cell named TOP holding `elements`, written as OASIS and indexed.
fn built(elements: Vec<rectilis_oasis::Element>) -> (tempfile::TempDir, rectilis_index::Index) {
    let lib = rectilis_oasis::OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![rectilis_oasis::Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = rectilis_oasis::WriteOptions {
        names: rectilis_oasis::NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: rectilis_oasis::Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    rectilis_oasis::write_oasis(&lib, &options, &mut bytes).unwrap();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.oas");
    std::fs::write(&src, &bytes).unwrap();
    let (index, _) = rectilis_index::open_or_build(
        &src,
        None,
        &rectilis_index::build::IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    (dir, index)
}

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> rectilis_oasis::Element {
    rectilis_oasis::Element::Rectangle(rectilis_oasis::Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn metal() -> rectilis_index::model::LayerKey {
    rectilis_index::model::LayerKey {
        layer: 1,
        datatype: 0,
    }
}

fn rule(space: u64, region_side: u64) -> rectilis_index::findings::Walk {
    rectilis_index::findings::Walk {
        rule: "M1.S.1".into(),
        measure: rectilis_index::findings::Rule::Space {
            key: metal().into(),
            space,
        },
        region_side,
    }
}

/// Collects what a walk reports.
fn walked(
    index: &rectilis_index::Index,
    walk: &rectilis_index::findings::Walk,
    over: Rect,
) -> (
    Vec<rectilis_index::findings::Finding>,
    rectilis_index::findings::WalkSummary,
) {
    let top = index.cell_by_name("TOP").unwrap();
    let mut found = Vec::new();
    let summary = rectilis_index::findings::walk(index, top, walk, over, &mut |f| {
        found.push(f.clone());
        rectilis_index::model::Control::Continue
    })
    .expect("the walk");
    (found, summary)
}

/// Walked in one piece, the answer is the region check's answer.
#[test]
fn a_walk_over_one_region_finds_what_the_region_check_finds() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 130, 0, 100, 100),
    ]);
    let over = rect(-500, -500, 700, 600);

    let (found, summary) = walked(&index, &rule(50, 0), over);

    assert_eq!(summary.regions, 1, "the area is one region at this side");
    assert_eq!(found.len(), 1, "one violation: the channel between them");
    assert_eq!(found[0].rule, "M1.S.1");
    assert_eq!(signed2(&found[0]), 2 * 30 * 100, "twice the channel's area");
    assert_eq!(summary.fused, 0, "nothing crossed a cut");
}

/// A violation seen by two halos is reported once, whole.
#[test]
fn a_violation_near_a_cut_is_reported_once() {
    // The channel sits at x = 1000, which is where the cut falls.
    let (_dir, index) = built(vec![
        rectangle(1, 900, 0, 100, 100),
        rectangle(1, 1030, 0, 100, 100),
    ]);
    let over = rect(0, 0, 2000, 1000);

    let (found, summary) = walked(&index, &rule(50, 1000), over);

    assert_eq!(summary.regions, 2, "cut into two regions");
    assert_eq!(found.len(), 1, "one violation, not one per region");
    assert_eq!(signed2(&found[0]), 2 * 30 * 100);
}

/// A violation longer than a region is one finding carrying the whole of it.
///
/// This is what the fuse at the cut is for. The channel runs 3,000 across five regions; every
/// region sees part of it and none sees all of it, and the walk reports it once with its whole
/// area - not five pieces, and not one piece truncated at the first cut.
#[test]
fn a_violation_that_crosses_several_cuts_is_one_finding_with_the_whole_of_it() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 3000, 100),
        rectangle(1, 0, 130, 3000, 100),
    ]);
    let over = rect(0, 0, 3000, 300);

    let (found, summary) = walked(&index, &rule(50, 600), over);

    assert_eq!(summary.regions, 5);
    assert_eq!(found.len(), 1, "one violation: {:?}", found.len());
    assert_eq!(
        signed2(&found[0]),
        2 * 3000 * 30,
        "the whole channel, not a region's worth of it"
    );
    assert_eq!(summary.fused, 1, "and it came out of the fuse");
}

/// A clean layer reports nothing, over as many regions as it likes.
#[test]
fn a_layer_that_keeps_the_rule_reports_nothing() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 300, 0, 100, 100),
    ]);
    let over = rect(0, 0, 1000, 1000);

    let (found, summary) = walked(&index, &rule(50, 200), over);

    assert!(found.is_empty(), "nothing: {found:?}");
    assert_eq!(summary.regions, 25);
    assert_eq!(summary.findings, 0);
}

/// Another layer's geometry is not the rule's business.
#[test]
fn a_rule_reads_only_its_own_layer() {
    let (_dir, index) = built(vec![
        rectangle(2, 0, 0, 100, 100),
        rectangle(2, 130, 0, 100, 100),
    ]);
    let over = rect(-500, -500, 700, 600);

    let (found, _) = walked(&index, &rule(50, 0), over);

    assert!(found.is_empty(), "layer 2 is not layer 1: {found:?}");
}

/// A caller that stops the walk is obeyed, and the summary says so.
#[test]
fn a_caller_can_stop_the_walk() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 130, 0, 100, 100),
        rectangle(1, 1000, 0, 100, 100),
        rectangle(1, 1130, 0, 100, 100),
    ]);
    let over = rect(0, 0, 2000, 200);
    let top = index.cell_by_name("TOP").unwrap();

    let mut seen = 0;
    let summary = rectilis_index::findings::walk(&index, top, &rule(50, 500), over, &mut |_| {
        seen += 1;
        rectilis_index::model::Control::Stop
    })
    .expect("the walk");

    assert_eq!(seen, 1, "the first finding and no more");
    assert!(summary.stopped);
}

/// A check of several rules stopped in the first walks no other: one rule summary, marked
/// stopped, so every surface reports the same partial answer.
#[test]
fn a_check_stopped_in_its_first_rule_walks_no_other() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 130, 0, 100, 100),
    ]);
    let top = index.cell_by_name("TOP").unwrap();
    let rules = [rule(50, 0), rule(60, 0)];
    let mut seen = Vec::new();
    let checked = rectilis_index::findings::check(&index, top, &rules, None, &mut |rule, _| {
        seen.push(rule);
        rectilis_index::model::Control::Stop
    })
    .expect("the check");
    assert_eq!(seen, [0]);
    assert_eq!(checked.rules.len(), 1);
    assert!(checked.stopped);
}

/// The area is resolved, and no rules and no box refused, before anything is walked: by the one
/// function every surface calls, with the one message each surface prints.
#[test]
fn a_check_of_no_rules_or_no_box_is_refused_before_it_walks() {
    use rectilis_index::findings::{CheckError, area};
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let top = index.cell_by_name("TOP").unwrap();
    let none = area(&index, top, &[], None).unwrap_err();
    assert!(matches!(none, CheckError::NoRules), "{none:?}");
    assert_eq!(none.code().as_str(), "invalid_argument");
    assert!(none.to_string().contains("at least one"), "{none}");
    assert_eq!(
        area(&index, top, &[rule(50, 0)], None).unwrap(),
        rect(0, 0, 100, 100)
    );
    let (_empty_dir, empty) = built(vec![]);
    let top = empty.cell_by_name("TOP").unwrap();
    let no_box = area(&empty, top, &[rule(50, 0)], None).unwrap_err();
    assert!(matches!(no_box, CheckError::NoBox), "{no_box:?}");
    assert_eq!(no_box.code().as_str(), "invalid_argument");
    let said = no_box.to_string();
    assert!(said.contains("--box") && said.contains("over="), "{said}");
    let given = rect(0, 0, 10, 10);
    assert_eq!(
        area(&empty, top, &[rule(50, 0)], Some(given)).unwrap(),
        given
    );
}

/// A violation inside one region, close enough to the cut that the next region's halo sees it
/// whole, is reported once.
///
/// This is the other half of the cut: the halo reaches a rule's width into the neighbour, so two
/// regions can both see a violation that only one of them holds. The one that holds it reports it;
/// the one that merely saw it leaves it alone.
#[test]
fn a_violation_a_rule_away_from_a_cut_is_reported_once() {
    // The cut falls at x = 1000, and the channel sits at 1010 to 1040: ten past the cut, so the
    // first region's halo of fifty covers the whole of it.
    let (_dir, index) = built(vec![
        rectangle(1, 910, 0, 100, 100),
        rectangle(1, 1040, 0, 100, 100),
    ]);
    let over = rect(0, 0, 2000, 1000);

    let (found, summary) = walked(&index, &rule(50, 1000), over);

    assert_eq!(summary.regions, 2);
    assert_eq!(
        found.len(),
        1,
        "one violation, not one per region that saw it"
    );
    assert_eq!(signed2(&found[0]), 2 * 30 * 100);
    assert_eq!(
        summary.fused, 0,
        "and it never crossed the cut, so nothing was fused"
    );
}

/// A finding says where it is and how much it covers, in the units a reader uses.
#[test]
fn a_finding_carries_its_box_and_its_area() {
    let region = region_of(&[(0, 0, 100, 100), (130, 0, 230, 100)]);

    let found = spacing(&region, "S.1", 50, rect(0, 0, 230, 100)).expect("a halo");

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].bbox(), Some(rect(100, 0, 130, 100)));
    assert_eq!(found[0].area().unwrap(), 30 * 100, "square database units");
    assert_eq!(
        signed2(&found[0]),
        2 * found[0].area().unwrap() as i128,
        "and the doubled form agrees with it"
    );
}

// ---------------------------------------------------------------------------------------
// Waivers.
// ---------------------------------------------------------------------------------------

use rectilis_index::findings::{Finding, Waiver, WaiverError, Waivers};

/// Twice the signed area of a finding's rings added up, which is its area for rings drawn the way
/// the check draws them: outlines counter-clockwise and holes clockwise.
fn signed2(finding: &Finding) -> i128 {
    finding.piece.iter().map(Polygon::area2).sum()
}

fn finding(rule: &str, x0: i64, y0: i64, x1: i64, y1: i64) -> Finding {
    Finding::new(rule, vec![rect_poly(x0, y0, x1, y1)])
}

fn waiver(rule: Option<&str>, tolerance: u64, x0: i64, y0: i64, x1: i64, y1: i64) -> Waiver {
    Waiver {
        rule: rule.map(str::to_string),
        scope: None,
        piece: vec![rect_poly(x0, y0, x1, y1)],
        tolerance,
        decider: Some("the owner".into()),
        reason: Some("agreed with the foundry".into()),
        date: Some("2026-10-31".into()),
    }
}

/// A waiver over the violation covers it, and carries its decision to the reader.
#[test]
fn a_waiver_over_the_violation_covers_it() {
    let mut set = Waivers::new(vec![waiver(None, 0, 90, -10, 140, 110)]).expect("prepared");

    let found = set
        .covering(&finding("S.1", 100, 0, 130, 100))
        .expect("the geometry");

    let covering = set.at(found.expect("the waiver covers it"));
    assert_eq!(covering.reason.as_deref(), Some("agreed with the foundry"));
    assert_eq!(covering.decider.as_deref(), Some("the owner"));
    assert_eq!(set.stale().count(), 0, "it was used");
}

/// A waiver that covers part of a violation does not cover it.
///
/// The half it does not cover is a real violation, and a waiver that hid it would be the one
/// thing a waiver must never do.
#[test]
fn a_waiver_over_part_of_a_violation_covers_nothing() {
    let mut set = Waivers::new(vec![waiver(None, 0, 100, 0, 130, 50)]).expect("prepared");

    let found = set
        .covering(&finding("S.1", 100, 0, 130, 100))
        .expect("the geometry");

    assert!(found.is_none(), "half a violation is still a violation");
    assert_eq!(set.stale().count(), 1, "and the waiver is stale");
}

/// A tolerance lets a violation sit a little outside the waiver's own geometry.
#[test]
fn a_tolerance_lets_a_violation_sit_a_little_outside() {
    let tight = Waivers::new(vec![waiver(None, 0, 100, 0, 130, 90)])
        .expect("prepared")
        .covering(&finding("S.1", 100, 0, 130, 100))
        .expect("the geometry")
        .is_some();
    let loose = Waivers::new(vec![waiver(None, 10, 100, 0, 130, 90)])
        .expect("prepared")
        .covering(&finding("S.1", 100, 0, 130, 100))
        .expect("the geometry")
        .is_some();

    assert!(!tight, "ten short of the violation, it does not cover it");
    assert!(loose, "with ten of tolerance it does");
}

/// A waiver names the rule it waives, and says nothing about another.
#[test]
fn a_waiver_for_another_rule_does_not_apply() {
    let mut set = Waivers::new(vec![waiver(Some("S.1"), 0, 90, -10, 140, 110)]).expect("prepared");

    let other = set
        .covering(&finding("W.1", 100, 0, 130, 100))
        .expect("the geometry");
    let same = set
        .covering(&finding("S.1", 100, 0, 130, 100))
        .expect("the geometry");

    assert!(other.is_none(), "a width rule is not a spacing rule");
    assert!(same.is_some());
}

/// A waiver that covered nothing is reported as stale, with what it carries.
///
/// This is the half of waiving that nobody provides, and without it over-waiving is permanent: a
/// waiver whose geometry has gone keeps suppressing nothing, for ever, invisibly.
#[test]
fn a_waiver_that_covered_nothing_is_stale() {
    let mut set = Waivers::new(vec![
        waiver(None, 0, 90, -10, 140, 110),
        waiver(None, 0, 9000, -10, 9100, 110),
    ])
    .expect("prepared");

    set.covering(&finding("S.1", 100, 0, 130, 100))
        .expect("the geometry");

    let stale: Vec<&Waiver> = set.stale().collect();
    assert_eq!(stale.len(), 1, "the second waiver covered nothing");
    assert_eq!(stale[0].piece[0].points[0].x, 9000, "and it is that one");
    assert_eq!(stale[0].date.as_deref(), Some("2026-10-31"));
    let counts: Vec<u64> = set.used().map(|(_, n)| n).collect();
    assert_eq!(counts, vec![1, 0]);
}

/// A waiver with a hole in it does not cover what sits in the hole.
#[test]
fn a_waiver_with_a_hole_does_not_cover_the_hole() {
    let frame = Waiver {
        rule: None,
        scope: None,
        piece: vec![rect_poly(0, 0, 300, 300), rect_poly(100, 100, 200, 200)],
        tolerance: 0,
        decider: None,
        reason: None,
        date: None,
    };
    let mut set = Waivers::new(vec![frame]).expect("prepared");

    let inside_the_hole = set
        .covering(&finding("S.1", 120, 120, 180, 180))
        .expect("the geometry");
    let on_the_frame = set
        .covering(&finding("S.1", 10, 10, 50, 50))
        .expect("the geometry");

    assert!(inside_the_hole.is_none(), "the hole is not waived");
    assert!(on_the_frame.is_some());
}

use rectilis_index::findings::{Change, Group, compare};

fn compared(before: &[Finding], after: &[Finding], tolerance: u64) -> Vec<Group> {
    compare(before, after, tolerance).expect("rectangular pieces")
}

/// A run compared with itself reports every violation as unchanged, and nothing as fixed or new.
///
/// The trivial case, and the one a reader checks the tool against first: if running the same
/// layout twice says anything moved, nothing the comparison says afterwards can be believed.
#[test]
fn a_run_compared_with_itself_is_unchanged_throughout() {
    let run = vec![
        finding("space 1/0:50", 0, 0, 100, 100),
        finding("space 1/0:50", 400, 0, 500, 100),
    ];

    let groups = compared(&run, &run, 0);

    assert_eq!(groups.len(), 2, "one group per violation: {groups:?}");
    for group in &groups {
        assert_eq!(group.change, Change::Unchanged);
        assert_eq!(group.before.len(), 1);
        assert_eq!(group.after.len(), 1);
    }
}

/// A finding wider than the range of one coordinate is compared rather than overflowing.
///
/// The sweep steps left of each finding by the widest box in the second run, and a box from the
/// bottom of the range to the top is wider than `i64` can say.
#[test]
fn a_finding_wider_than_half_the_coordinate_range_is_compared() {
    let wide = finding("space 1/0:50", i64::MIN + 1, 0, i64::MAX - 1, 100);

    let groups = compared(std::slice::from_ref(&wide), std::slice::from_ref(&wide), 0);

    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].change, Change::Unchanged);
}

/// A violation in the first run and nowhere in the second is fixed.
#[test]
fn a_violation_only_in_the_first_run_is_fixed() {
    let groups = compared(&[finding("space 1/0:50", 0, 0, 100, 100)], &[], 0);

    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].change, Change::Fixed);
    assert_eq!(groups[0].before, vec![0]);
    assert!(groups[0].after.is_empty());
}

/// A violation in the second run and nowhere in the first is new.
#[test]
fn a_violation_only_in_the_second_run_is_new() {
    let groups = compared(&[], &[finding("space 1/0:50", 0, 0, 100, 100)], 0);

    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].change, Change::New);
    assert!(groups[0].before.is_empty());
    assert_eq!(groups[0].after, vec![0]);
}

/// A violation that shrank is one changed violation, not one fixed and one new.
///
/// This is the whole reason the comparison is geometric. An identity-free row join has no way to
/// see that the two rows are the same place in the layout, so it reports the edit as two
/// unrelated events and leaves a reader to work out that the second is the remains of the first.
#[test]
fn a_violation_that_shrank_is_changed_rather_than_fixed_and_new() {
    let groups = compared(
        &[finding("space 1/0:50", 0, 0, 100, 100)],
        &[finding("space 1/0:50", 0, 0, 100, 40)],
        0,
    );

    assert_eq!(groups.len(), 1, "one place, one group: {groups:?}");
    assert_eq!(groups[0].change, Change::Changed);
    assert_eq!(groups[0].before, vec![0]);
    assert_eq!(groups[0].after, vec![0]);
}

/// A violation half of which was fixed, leaving two, is one group rather than three.
///
/// A fix in the middle of a long violation splits it, so the two runs do not even agree on how
/// many violations there are. Grouping by what overlaps what is what survives that: the group
/// holds one violation before and two after, and says the place is still broken.
#[test]
fn a_violation_that_split_in_two_is_one_group_not_three() {
    let groups = compared(
        &[finding("space 1/0:50", 0, 0, 300, 10)],
        &[
            finding("space 1/0:50", 0, 0, 100, 10),
            finding("space 1/0:50", 200, 0, 300, 10),
        ],
        0,
    );

    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].change, Change::Changed);
    assert_eq!(groups[0].before, vec![0]);
    assert_eq!(
        groups[0].after,
        vec![0, 1],
        "both halves, in the file's order"
    );
}

/// Two violations that an edit joined into one are one group, the other way round.
#[test]
fn two_violations_that_became_one_are_one_group() {
    let groups = compared(
        &[
            finding("space 1/0:50", 0, 0, 100, 10),
            finding("space 1/0:50", 200, 0, 300, 10),
        ],
        &[finding("space 1/0:50", 0, 0, 300, 10)],
        0,
    );

    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].change, Change::Changed);
    assert_eq!(groups[0].before, vec![0, 1]);
    assert_eq!(groups[0].after, vec![0]);
}

/// The same place under another rule is another violation, however exactly the geometry agrees.
///
/// Two rules broken at one place are two violations, and fixing one does not touch the other. A
/// comparison that matched on geometry alone would report the pair as unchanged and hide that the
/// layout now breaks a different rule there.
#[test]
fn the_same_place_under_another_rule_is_another_violation() {
    let groups = compared(
        &[finding("space 1/0:50", 0, 0, 100, 100)],
        &[finding("space 2/0:70", 0, 0, 100, 100)],
        0,
    );

    assert_eq!(groups.len(), 2, "{groups:?}");
    let mut changes: Vec<&Change> = groups.iter().map(|g| &g.change).collect();
    changes.sort_by_key(|c| format!("{c:?}"));
    assert_eq!(changes, vec![&Change::Fixed, &Change::New]);
}

/// A violation that moved clear of where it was is one fixed and one new, with no tolerance.
///
/// Honest rather than helpful: the comparison knows the two runs' geometry and nothing about what
/// the editor did between them, so a violation that no longer touches where it was is not
/// evidence of the same violation having moved. A caller who knows the layout shifted says so
/// with a tolerance.
#[test]
fn a_violation_that_moved_clear_of_itself_is_fixed_and_new() {
    let groups = compared(
        &[finding("space 1/0:50", 0, 0, 100, 100)],
        &[finding("space 1/0:50", 110, 0, 210, 100)],
        0,
    );

    assert_eq!(groups.len(), 2, "{groups:?}");
    assert_eq!(groups[0].change, Change::Fixed);
    assert_eq!(groups[1].change, Change::New);
}

/// A tolerance matches a violation that moved no further than the tolerance allows.
#[test]
fn a_tolerance_matches_a_violation_that_moved_within_it() {
    let before = [finding("space 1/0:50", 0, 0, 100, 100)];
    let after = [finding("space 1/0:50", 110, 0, 210, 100)];

    let groups = compared(&before, &after, 20);

    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].change, Change::Changed);
}

/// A tolerance does not make a violation that stayed where it was read as changed.
///
/// The tolerance decides what counts as the same place; it must not decide what counts as the
/// same geometry. Growing both sides before comparing them would call every pair of violations
/// within the tolerance unchanged, which is the one answer that loses a real regression.
#[test]
fn a_tolerance_does_not_blur_what_counts_as_unchanged() {
    let before = [finding("space 1/0:50", 0, 0, 100, 100)];
    let after = [finding("space 1/0:50", 0, 0, 100, 90)];

    let groups = compared(&before, &after, 50);

    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(
        groups[0].change,
        Change::Changed,
        "ten units smaller, and the tolerance is for matching rather than for measuring"
    );
}

/// Two violations that only touch at an edge are two places, not one.
///
/// Overlap is by area. Were a shared edge enough, a row of adjacent findings would chain into one
/// group and the comparison would report a whole layer as one violation that changed.
#[test]
fn two_violations_that_only_touch_are_not_the_same_place() {
    let groups = compared(
        &[finding("space 1/0:50", 0, 0, 100, 100)],
        &[finding("space 1/0:50", 100, 0, 200, 100)],
        0,
    );

    assert_eq!(groups.len(), 2, "{groups:?}");
}

/// A tolerance is spent once, not once on each side.
///
/// The tolerance says how far a violation may have moved. Growing both runs' geometry before
/// matching would let a violation that moved twice as far still match, and the number a caller
/// gave would mean something other than what it says.
#[test]
fn a_tolerance_is_spent_once_rather_than_on_both_sides() {
    let before = [finding("space 1/0:50", 0, 0, 100, 100)];
    // Ten clear of where it was, so a tolerance of six is not enough - though three on each side
    // would be.
    let after = [finding("space 1/0:50", 110, 0, 210, 100)];

    let groups = compared(&before, &after, 6);

    assert_eq!(groups.len(), 2, "{groups:?}");
    assert_eq!(groups[0].change, Change::Fixed);
    assert_eq!(groups[1].change, Change::New);
}

/// Two findings whose boxes overlap but whose geometry does not are two places.
///
/// The box is a filter on what to compare, never the comparison: a violation in the notch of an
/// L-shaped one shares its box and touches none of it. Matching on boxes would call the pair one
/// place and report a regression inside a shape as a change to the shape around it.
#[test]
fn a_box_that_overlaps_is_not_geometry_that_overlaps() {
    let notched = Finding::new(
        "space 1/0:50",
        vec![Polygon {
            points: vec![
                Point::new(0, 0),
                Point::new(100, 0),
                Point::new(100, 50),
                Point::new(50, 50),
                Point::new(50, 100),
                Point::new(0, 100),
            ],
        }],
    );

    let groups = compared(&[notched], &[finding("space 1/0:50", 60, 60, 90, 90)], 0);

    assert_eq!(
        groups.len(),
        2,
        "inside the notch is not inside it: {groups:?}"
    );
}

/// A wide finding is matched by a narrow one it covers, however far to the left it began.
///
/// The sweep that keeps a comparison of two large runs out of quadratic time scans the second
/// run in order of each finding's left edge. Where that scan starts is the whole of its
/// soundness: a finding wide enough begins far to the left of the one it covers, so the scan
/// starts a widest finding earlier than the box being matched. Starting at the box itself would
/// miss exactly this pair, and only for the widest findings in a run.
#[test]
fn a_narrow_violation_is_matched_by_a_wide_one_that_covers_it() {
    let groups = compared(
        &[finding("space 1/0:50", 1000, 0, 1010, 100)],
        &[finding("space 1/0:50", 0, 0, 2000, 100)],
        0,
    );

    assert_eq!(groups.len(), 1, "one place: {groups:?}");
    assert_eq!(groups[0].change, Change::Changed);
}

use rectilis_index::findings::Rule;

fn layer(n: u64) -> rectilis_index::model::LayerKey {
    rectilis_index::model::LayerKey {
        layer: n,
        datatype: 0,
    }
}

fn measuring(measure: Rule, region_side: u64) -> rectilis_index::findings::Walk {
    rectilis_index::findings::Walk {
        rule: "R.1".into(),
        measure,
        region_side,
    }
}

/// A shape narrower than the rule is a width finding, and the finding is the narrow part.
#[test]
fn a_shape_narrower_than_the_rule_is_a_width_finding() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 30, 500)]);
    let walk = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 50,
        },
        0,
    );

    let (found, summary) = walked(&index, &walk, rect(-100, -100, 600, 600));

    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].rule, "R.1");
    assert_eq!(
        found[0].area().unwrap(),
        30 * 500,
        "the whole bar is narrower than the rule"
    );
    assert_eq!(summary.findings, 1);
}

/// A shape wide enough reports nothing, which is the rule being kept.
#[test]
fn a_shape_wide_enough_for_the_width_rule_reports_nothing() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 500)]);
    let walk = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 50,
        },
        0,
    );

    let (found, _) = walked(&index, &walk, rect(-100, -100, 600, 600));

    assert!(found.is_empty(), "{found:?}");
}

/// A narrow shape longer than a region is one finding carrying the whole of it.
///
/// The width rule is a morphological question like the spacing rule, so it breaks the same way at
/// a cut: a shape cut at a region's edge is as narrow there as the cut makes it. The halo and the
/// fuse are what the two rules share, and this is the test that says the width rule is walked with
/// them rather than beside them.
#[test]
fn a_narrow_shape_longer_than_a_region_is_one_width_finding() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 30, 2000)]);
    let whole = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 50,
        },
        0,
    );
    let cut = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 50,
        },
        600,
    );
    let over = rect(-100, -100, 2100, 2100);

    let (uncut, _) = walked(&index, &whole, over);
    let (in_pieces, summary) = walked(&index, &cut, over);

    assert_eq!(
        in_pieces.len(),
        1,
        "one violation however the area was cut: {in_pieces:?}"
    );
    assert_eq!(
        in_pieces[0].area().unwrap(),
        30 * 2000,
        "and the whole of it"
    );
    assert_eq!(in_pieces[0].area().unwrap(), uncut[0].area().unwrap());
    assert_eq!(summary.fused, 1, "it came out of the fuse at the cuts");
}

/// Two narrow bars meeting at a single corner are one width finding, with one outline round both.
///
/// A piece is connected as a closed set, so the corner joins them, and the finding has to say so
/// in its rings as well as its count: one outline first, walked on through the corner, and a box
/// that holds both bars. The same at every region side, including one whose cut runs through the
/// corner itself.
#[test]
fn narrow_bars_meeting_at_a_corner_are_one_finding_with_one_outline() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 30, 300),
        rectangle(1, 30, 300, 30, 300),
    ]);
    let over = rect(-100, -100, 700, 700);
    for side in [0, 97, 300, 450] {
        let walk = measuring(
            Rule::Width {
                key: layer(1).into(),
                width: 50,
            },
            side,
        );

        let (found, _) = walked(&index, &walk, over);

        assert_eq!(found.len(), 1, "region side {side}: {found:?}");
        let outer: Vec<i128> = found[0]
            .piece
            .iter()
            .map(Polygon::area2)
            .filter(|a| *a > 0)
            .collect();
        assert_eq!(outer.len(), 1, "region side {side}: one outline: {found:?}");
        assert_eq!(
            found[0].bbox(),
            Some(rect(0, 0, 60, 600)),
            "region side {side}"
        );
        assert_eq!(found[0].area().unwrap(), 2 * 30 * 300, "region side {side}");
    }
}

/// Two parts of a violation that meet only at a corner are one finding, and a waiver drawn over
/// the finding has to take both parts: with the second read as a hole the finding was its first
/// part alone, so a waiver of that part hid the other.
#[test]
fn a_waiver_of_one_part_of_a_violation_joined_at_a_corner_leaves_the_other() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 20, 100),
        rectangle(1, 20, 100, 20, 100),
    ]);
    let walk = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 30,
        },
        0,
    );

    let (found, _) = walked(&index, &walk, whole(&index));

    assert_eq!(found.len(), 1, "one piece, joined at the corner: {found:?}");
    assert_eq!(
        found[0].piece.len(),
        1,
        "one outline, walked through the corner"
    );
    assert_eq!(found[0].area().unwrap(), 2 * 20 * 100);
    assert_eq!(found[0].bbox(), Some(rect(0, 0, 40, 200)));
    let mut set = Waivers::new(vec![Waiver {
        rule: None,
        scope: None,
        piece: found[0].piece.clone(),
        tolerance: 0,
        decider: None,
        reason: None,
        date: None,
    }])
    .expect("prepared");
    assert!(
        set.covering(&found[0]).expect("the geometry").is_some(),
        "a waiver of the finding's own rings covers it"
    );
    let mut half = Waivers::new(vec![waiver(None, 0, 0, 0, 20, 100)]).expect("prepared");
    assert!(
        half.covering(&found[0]).expect("the geometry").is_none(),
        "a waiver of one part leaves the other standing"
    );
}

/// A shape that its enclosing layer does not cover with the rule to spare is an enclosure finding,
/// and the finding is the ring that is short, not the whole shape.
#[test]
fn a_shape_not_enclosed_far_enough_is_an_enclosure_finding() {
    let (_dir, index) = built(vec![
        rectangle(1, 100, 100, 100, 100),
        rectangle(2, 50, 50, 200, 200),
    ]);
    let walk = measuring(
        Rule::Enclosure {
            key: layer(1).into(),
            by: layer(2).into(),
            enclosure: 60,
        },
        0,
    );

    let (found, _) = walked(&index, &walk, rect(-100, -100, 400, 400));

    assert_eq!(found.len(), 1, "{found:?}");
    // The outer layer has 50 of margin all round and the rule asks for 60, so what is short is
    // the band of the inner shape that is not 60 inside the outer one: a ring, with the middle
    // of the shape not claimed.
    assert_eq!(found[0].area().unwrap(), 100 * 100 - 80 * 80);
    assert_eq!(found[0].piece.len(), 2, "an outline and the hole in it");
}

/// A shape enclosed with the rule to spare reports nothing.
#[test]
fn a_shape_enclosed_with_room_to_spare_reports_nothing() {
    let (_dir, index) = built(vec![
        rectangle(1, 100, 100, 100, 100),
        rectangle(2, 50, 50, 200, 200),
    ]);
    let walk = measuring(
        Rule::Enclosure {
            key: layer(1).into(),
            by: layer(2).into(),
            enclosure: 30,
        },
        0,
    );

    let (found, _) = walked(&index, &walk, rect(-100, -100, 400, 400));

    assert!(
        found.is_empty(),
        "fifty of margin keeps a rule of thirty: {found:?}"
    );
}

/// An enclosure rule with nothing to enclose it reports the whole shape.
///
/// The case that says the rule reads its second layer at all: were the enclosing layer dropped,
/// or read as the first one by mistake, a shape alone would come out either clean or enclosed by
/// itself. It is neither - it is wholly unenclosed.
#[test]
fn an_enclosure_rule_with_no_enclosing_layer_reports_the_whole_shape() {
    let (_dir, index) = built(vec![rectangle(1, 100, 100, 100, 100)]);
    let walk = measuring(
        Rule::Enclosure {
            key: layer(1).into(),
            by: layer(2).into(),
            enclosure: 60,
        },
        0,
    );

    let (found, _) = walked(&index, &walk, rect(-100, -100, 400, 400));

    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].area().unwrap(), 100 * 100);
}

/// A wide shape cut by a region boundary is not a width violation.
///
/// A square wide enough for the rule, cut so that one region covers only a strip of it, is as
/// narrow as the cutting makes it and nothing else. How the area is cut must not change the
/// answer, and this is the width rule's case of that.
#[test]
fn a_wide_shape_cut_by_a_region_boundary_is_not_narrow() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let walk = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 50,
        },
        80,
    );

    let (found, summary) = walked(&index, &walk, rect(0, 0, 160, 160));

    assert!(summary.regions > 1, "the square is cut: {summary:?}");
    assert!(
        found.is_empty(),
        "a hundred across keeps a rule of fifty: {found:?}"
    );
}

/// A shape its layer encloses well is not an enclosure violation at a region boundary.
///
/// The enclosure rule shrinks the enclosing layer, so a layer cut at the edge of what was read
/// would shrink away from that cut and the shapes near it would look unenclosed. How the area is
/// cut must not change the answer, and this is the enclosure rule's case of that.
#[test]
fn a_well_enclosed_shape_is_not_a_violation_at_a_region_boundary() {
    let (_dir, index) = built(vec![
        rectangle(1, 50, 100, 200, 100),
        rectangle(2, 0, 0, 300, 300),
    ]);
    let walk = measuring(
        Rule::Enclosure {
            key: layer(1).into(),
            by: layer(2).into(),
            enclosure: 30,
        },
        150,
    );

    let (found, summary) = walked(&index, &walk, rect(0, 0, 300, 300));

    assert!(summary.regions > 1, "the shape is cut: {summary:?}");
    assert!(
        found.is_empty(),
        "thirty of room is kept all round, however the area was cut: {found:?}"
    );
}

/// A window inside a shape is not an edge of the shape, however small the window.
///
/// The width rule is morphological, so its answer must not depend on how far the walk looked. The
/// query answering with whole shapes rather than shapes cut to the window is what this holds; it
/// is not enough on its own, because a shape that abuts one of them beyond the halo is still not
/// read, which is why a region reports only what lies inside it
/// (`a_long_rail_is_judged_with_the_pad_beyond_a_regions_halo`).
#[test]
fn the_walk_reads_a_shape_whole_rather_than_cut_to_its_window() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 1000, 1000)]);
    let walk = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 50,
        },
        // One region, well inside the shape: were the shape cut to it, what came back would be
        // 100 across and the rule of 900 below would find nothing wide enough.
        0,
    );
    let inside = rect(400, 400, 500, 500);

    let (found, _) = walked(&index, &walk, inside);
    assert!(
        found.is_empty(),
        "the window is not an edge of the shape: {found:?}"
    );

    let wide = measuring(
        Rule::Width {
            key: layer(1).into(),
            width: 900,
        },
        0,
    );
    let (short, _) = walked(&index, &wide, inside);
    assert!(
        short.is_empty(),
        "a thousand across keeps a rule of nine hundred, which only the whole shape can say: \
         {short:?}"
    );
}

/// A rule measuring less than two units is refused rather than answered with nothing.
///
/// Every one of these rules is a question about what fits in a gap or a shape, and nothing that is
/// not touching keeps less than two units apart on this grid, so such a rule reports nothing for
/// every layout it is ever run on. A silent empty answer is the worst of the three possible
/// behaviours: the caller reads it as the rule being kept. The command line refuses it in its
/// parser, which covers the text a person types; this covers every caller, because the reason is
/// the measurement's and not the argument's.
#[test]
fn a_rule_measuring_under_two_units_is_refused_rather_than_answering_nothing() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let top = index.cell_by_name("TOP").unwrap();

    for measure in [
        Rule::Space {
            key: layer(1).into(),
            space: 1,
        },
        Rule::Width {
            key: layer(1).into(),
            width: 0,
        },
        Rule::Enclosure {
            key: layer(1).into(),
            by: layer(2).into(),
            enclosure: 1,
        },
    ] {
        let walk = measuring(measure.clone(), 0);
        let answer = rectilis_index::findings::walk(
            &index,
            top,
            &walk,
            rect(-100, -100, 600, 600),
            &mut |_| rectilis_index::model::Control::Continue,
        );
        let Err(rectilis_index::findings::WalkError::RuleTooSmall(reach)) = answer else {
            panic!("{measure:?} should be refused, got {answer:?}");
        };
        assert_eq!(reach, measure.reach());
    }
}

/// A rule names itself, so the three surfaces do not each spell the name their own way.
///
/// `Walk::rule` is the caller's own name for a rule, because a real deck has one ("M1.S.1") and
/// the report should carry it. A caller who has no such name wants a name anyway, and three
/// surfaces each formatting one is three formats one edit apart.
#[test]
fn a_rule_names_itself_the_same_way_whoever_asks() {
    assert_eq!(
        Rule::Space {
            key: layer(1).into(),
            space: 50
        }
        .name(),
        "space 1/0:50"
    );
    assert_eq!(
        Rule::Width {
            key: layer(1).into(),
            width: 60
        }
        .name(),
        "width 1/0:60"
    );
    assert_eq!(
        Rule::Enclosure {
            key: rectilis_index::model::LayerKey {
                layer: 1,
                datatype: 2
            }
            .into(),
            by: layer(3).into(),
            enclosure: 30
        }
        .name(),
        "enclosure 1/2 in 3/0:30"
    );
}

/// The region size does not change the answer, including when the halo's own edge lands just past
/// the layer's.
///
/// This is the property the walk exists for, and it was broken for a geometry no earlier test had:
/// the area checked ends exactly where the shapes do, and the regions do not divide it evenly, so
/// a region in the *middle* of the walk has a halo reaching ten units past the top of both bars.
/// The spacing rule is taken against a box as the edge of the world, so that ten-unit strip of
/// nothing between the bars' top edge and the halo's own was a gap narrower than the rule - a
/// violation the layout does not hold. It joined the real channel, which does reach that far, so
/// the walk reported one finding of the right shape and the wrong area, and only at some region
/// sizes.
///
/// Two bars 1,000 tall with a 30-unit channel between them: one violation of 30,000 square units,
/// at every region size there is.
#[test]
fn the_region_size_does_not_change_the_answer_when_the_halo_passes_the_layer() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 1000),
        rectangle(1, 130, 0, 100, 1000),
    ]);
    let top = index.cell_by_name("TOP").unwrap();
    let over = index.cell(top).unwrap().bbox.expect("the cell has a box");

    for side in [0, 60, 137, 500, 100_000] {
        let (found, _) = walked(&index, &rule(50, side), over);

        assert_eq!(
            found.len(),
            1,
            "one violation at a side of {side}: {found:?}"
        );
        assert_eq!(
            found[0].area().unwrap(),
            30 * 1000,
            "the channel and nothing else, at a side of {side}: {:?}",
            found[0].bbox()
        );
    }
}

// ---------------------------------------------------------------------------------------
// The area rule, which is the first one that is not local.
// ---------------------------------------------------------------------------------------

fn area_rule(area: u64, region_side: u64) -> rectilis_index::findings::Walk {
    rectilis_index::findings::Walk {
        rule: "M1.A.1".into(),
        measure: rectilis_index::findings::Rule::Area {
            key: metal().into(),
            area,
        },
        region_side,
    }
}

/// The whole cell, which is what an area rule is answered over.
fn whole(index: &rectilis_index::Index) -> Rect {
    let top = index.cell_by_name("TOP").unwrap();
    index.cell(top).unwrap().bbox.expect("the cell has a box")
}

/// An area rule reports the shapes that do not reach it, and the shape itself is the finding.
///
/// Every other rule reports *where* it is broken - a gap, a narrow waist, an uncovered edge - and
/// that place is a part of the layout smaller than the shapes bounding it. An area rule has no
/// such place: what is wrong is the shape, so the shape is what the finding carries.
#[test]
fn an_area_rule_reports_the_shapes_that_do_not_reach_it() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10, 10),     // 100 square units
        rectangle(1, 200, 0, 100, 100), // 10,000, which keeps the rule
        rectangle(1, 400, 0, 20, 30),   // 600
    ]);

    let (found, summary) = walked(&index, &area_rule(1_000, 0), whole(&index));

    let mut areas: Vec<u128> = found.iter().map(|f| f.area().unwrap()).collect();
    areas.sort_unstable();
    assert_eq!(
        areas,
        vec![100, 600],
        "the two small shapes and not the large one"
    );
    assert_eq!(summary.findings, 2);
    assert!(found.iter().all(|f| f.rule == "M1.A.1"));
}

/// The rule is measured on the merged shape, not on the rectangles somebody drew.
///
/// Two abutting rectangles are one shape and one net, so a deck's minimum area is the area of what
/// they make together. Measuring the drawn rectangles would report both halves of a shape that
/// keeps the rule, which is the same mistake as measuring a layer before merging it.
#[test]
fn an_area_rule_measures_the_merged_shape_and_not_the_drawn_rectangles() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10, 50),  // 500 on its own
        rectangle(1, 10, 0, 10, 50), // 500 on its own, abutting the first
    ]);

    let (found, _) = walked(&index, &area_rule(600, 0), whole(&index));

    assert!(
        found.is_empty(),
        "one shape of 1,000 square units keeps a rule of 600: {found:?}"
    );
}

/// A hole is not area, so a shape does not reach the rule on the strength of what it does not hold.
///
/// The field keeps the hole's own size as a separate rule, which is the proof that the two are
/// different questions: a minimum area asks how much there is, and a minimum enclosed area asks
/// how big the gaps in it are.
#[test]
fn an_area_rule_does_not_count_a_hole_as_area() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
        rectangle(1, 80, 20, 20, 60),
    ]);

    let (found, _) = walked(&index, &area_rule(8_000, 0), whole(&index));

    assert_eq!(found.len(), 1, "one shape: {found:?}");
    assert_eq!(
        found[0].area().unwrap(),
        100 * 100 - 60 * 60,
        "the frame, with the hole it encloses taken off"
    );
}

/// The region size does not change what an area rule finds, which it has no right to by itself.
///
/// An area is a property of a whole shape, so a region that measured only the part it holds would
/// report a shape that keeps the rule. The answer is correct because of the reach: a region is
/// read with a halo of the rule's own area, which is at least the shape's extent for anything that
/// could break the rule, so every region that sees part of such a shape sees all of it. The cuts
/// then only decide how the answer is reported, not what it is - a piece reaching a cut is carried
/// and fused at the end, so one violation is one finding however many regions saw it. Breaking
/// either half is what this test catches, and nothing else in the suite does: a 1,000 by 10 bar is
/// 10,000 square units whole and 1,370 in a region 137 wide.
#[test]
fn the_region_size_does_not_change_what_an_area_rule_finds() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 1000, 10),   // 10,000 square units, under the rule
        rectangle(1, 0, 500, 300, 300), // 90,000, which keeps it
    ]);
    let over = whole(&index);

    for side in [0, 60, 137, 500, 100_000] {
        let (found, summary) = walked(&index, &area_rule(20_000, side), over);

        assert_eq!(
            found.len(),
            1,
            "one shape under the rule at a side of {side}: {found:?}"
        );
        assert_eq!(
            found[0].area().unwrap(),
            1000 * 10,
            "the whole bar at a side of {side}, not the part one region holds"
        );
        // The number above is only right because the decision waited for the fuse, so the test
        // says which arm answered: cut the area at all and the bar crosses a cut.
        assert_eq!(
            summary.fused,
            u64::from(summary.regions > 1),
            "a cut bar is measured after the fuse, a whole one as its region is read \
             (side {side}, {} regions)",
            summary.regions
        );
    }
}

/// An area rule measuring under two square units is refused, for its own reason.
///
/// A distance rule under two units is kept by anything that is not touching. An area rule under
/// two square units is kept by every shape there is, because the smallest shape this grid can hold
/// is one unit by one and so has an area of one. The answer is the same refusal and the reason is
/// not, so the walk says which.
#[test]
fn an_area_rule_measuring_under_two_square_units_is_refused() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let top = index.cell_by_name("TOP").unwrap();
    let over = whole(&index);

    for area in [0, 1] {
        let refused =
            rectilis_index::findings::walk(&index, top, &area_rule(area, 0), over, &mut |_| {
                rectilis_index::model::Control::Continue
            });
        match refused {
            Err(rectilis_index::findings::WalkError::AreaRuleTooSmall(n)) => assert_eq!(n, area),
            other => panic!("a rule of {area} square units should be refused: {other:?}"),
        }
    }
}

/// An area rule can be answered over part of a cell, because a shape that leaves it keeps the rule.
///
/// The reach makes this work, and it is worth saying why it is sound rather than lucky. A connected
/// shape spanning `n` units needs at least one unit of area in each of those `n` columns, so its
/// area is at least `n`. A shape reaching the rule's own area past the box therefore holds at least
/// that much and keeps the rule - so what the walk could not read cannot have changed the answer.
/// The small shape inside the box is reported and the large one straddling its edge is not.
#[test]
fn an_area_rule_can_be_answered_over_part_of_a_cell() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10, 10),
        // 300 by 300 is 90,000 square units, and it crosses the edge of the box below.
        rectangle(1, 400, 400, 300, 300),
    ]);
    let top = index.cell_by_name("TOP").unwrap();
    let part = rect(0, 0, 500, 500);

    let mut found = Vec::new();
    rectilis_index::findings::walk(&index, top, &area_rule(20_000, 0), part, &mut |f| {
        found.push(f.clone());
        rectilis_index::model::Control::Continue
    })
    .expect("a window is an answerable area rule");

    assert_eq!(found.len(), 1, "the small shape only: {found:?}");
    assert_eq!(found[0].area().unwrap(), 100);
}

/// A chosen region is at least twice the rule's reach, or the read is mostly halo.
///
/// Every region is read with a halo of the reach on all sides, so a region of side `s` reads
/// `(s + 2 * reach)` squared. A region narrower than the reach is therefore nearly all halo, and
/// the cutting costs more than it saves. Twice the reach caps that waste at four times the region,
/// which is what the walk chooses when the caller leaves the side to it. It never mattered for the
/// three rules whose reach is a clearance; it matters a great deal for an area rule, where the
/// reach is the rule's own area. Measured on a real block: 150 s at the side a plain 64-by-64
/// division chose, against 6 s at twice the reach, for the same 537 findings.
#[test]
fn a_chosen_region_is_at_least_twice_the_rules_reach() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let over = whole(&index);

    let (_, summary) = walked(&index, &area_rule(20_000, 0), over);

    assert!(
        summary.region_side >= 2 * 20_000,
        "a side of {} is under twice the reach",
        summary.region_side
    );
    // A side the caller gives is the caller's, however wasteful.
    let (_, asked) = walked(&index, &area_rule(20_000, 137), over);
    assert_eq!(asked.region_side, 137);
}

/// The name an area rule gives itself says square units, because the number is not a distance.
#[test]
fn an_area_rule_names_itself_by_its_layer_and_its_area() {
    assert_eq!(
        rectilis_index::findings::Rule::Area {
            key: metal().into(),
            area: 1_000
        }
        .name(),
        "area 1/0:1000"
    );
}

/// A chain of abutting shapes is one shape, however many regions it takes to read it.
///
/// This is the geometry the reach actually has to carry, and the test above does not reach it: the
/// query answers with whole shapes, so a single long shape has the same area in every region that
/// sees it, and a region that measured only what it holds would have got that one right by luck. A
/// chain is different. Ten 100 by 100 squares in a row are one shape of 100,000 square units, and
/// a region 137 wide holds two of them - 20,000, which is under the rule. Measure what the region
/// holds and the layout is reported for a violation it does not have, as many times as there are
/// regions. What stops that is the halo: a rule of 50,000 is read with 50,000 on every side, far
/// past the chain's 1,000 of extent, so every region reads the whole chain. This is the test that
/// says so, and it fails under an implementation that measures the part a region holds.
#[test]
fn a_chain_of_abutting_shapes_is_one_shape_however_many_regions_read_it() {
    let squares: Vec<rectilis_oasis::Element> = (0..10)
        .map(|i| rectangle(1, i * 100, 0, 100, 100))
        .collect();
    let (_dir, index) = built(squares);
    let over = whole(&index);

    for side in [0, 137, 500, 100_000] {
        let (found, summary) = walked(&index, &area_rule(50_000, side), over);

        assert!(
            found.is_empty(),
            "one shape of 100,000 square units keeps a rule of 50,000, at a side of {side}: \
             {found:?} over {} regions",
            summary.regions
        );
    }
}

/// The same chain under a rule it really does break is reported once, and whole.
///
/// The arm above only proves that nothing is invented. A rule the chain breaks proves the other
/// half: the fuse joins what the regions read into one finding carrying the whole shape, rather
/// than one finding per region or one per drawn square.
#[test]
fn a_chain_that_breaks_the_rule_is_one_finding_carrying_the_whole_of_it() {
    let squares: Vec<rectilis_oasis::Element> = (0..10)
        .map(|i| rectangle(1, i * 100, 0, 100, 100))
        .collect();
    let (_dir, index) = built(squares);
    let over = whole(&index);

    for side in [0, 137, 500, 100_000] {
        let (found, _) = walked(&index, &area_rule(200_000, side), over);

        assert_eq!(found.len(), 1, "one shape at a side of {side}: {found:?}");
        assert_eq!(
            found[0].area().unwrap(),
            100_000,
            "the whole chain at a side of {side}"
        );
        assert_eq!(
            found[0].bbox(),
            Some(rect(0, 0, 1000, 100)),
            "the chain's own box at a side of {side}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// The enclosed-area rule, which is about the holes rather than the shapes.
// ---------------------------------------------------------------------------------------

fn enclosed_rule(area: u64, region_side: u64) -> rectilis_index::findings::Walk {
    rectilis_index::findings::Walk {
        rule: "M1.EA.1".into(),
        measure: rectilis_index::findings::Rule::EnclosedArea {
            key: metal().into(),
            area,
        },
        region_side,
    }
}

/// An enclosed-area rule reports the holes that are too small, and the hole is the finding.
///
/// The field keeps this separate from the minimum area, and the two numbers differ in a real deck,
/// because they are different questions: a minimum area asks how much metal an island holds, and a
/// minimum enclosed area asks how large the voids in it are. So the thing reported is the void -
/// geometry that is *not* on the layer, which is the shape of answer a spacing finding also has.
#[test]
fn an_enclosed_area_rule_reports_the_holes_that_are_too_small() {
    // A frame 100 by 100 with a 60 by 60 hole: the hole holds 3,600 square units.
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
        rectangle(1, 80, 20, 20, 60),
    ]);

    let (found, _) = walked(&index, &enclosed_rule(4_000, 0), whole(&index));

    assert_eq!(found.len(), 1, "the one hole: {found:?}");
    assert_eq!(
        found[0].area().unwrap(),
        60 * 60,
        "the void, not the frame around it"
    );
    assert_eq!(found[0].bbox(), Some(rect(20, 20, 80, 80)));
}

/// A hole large enough keeps the rule, and the shape around it is never the finding.
#[test]
fn a_hole_large_enough_keeps_the_enclosed_area_rule() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
        rectangle(1, 80, 20, 20, 60),
    ]);

    let (found, _) = walked(&index, &enclosed_rule(3_000, 0), whole(&index));

    assert!(
        found.is_empty(),
        "a hole of 3,600 keeps a rule of 3,000: {found:?}"
    );
}

/// The room around a shape is not a hole, however small the shape is.
///
/// This is what the bounded-component definition buys: the outside is one component of the
/// complement and it is unbounded, so nothing special has to be said about it.
#[test]
fn the_room_around_a_shape_is_not_a_hole() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 10, 10)]);

    let (found, _) = walked(&index, &enclosed_rule(1_000_000, 0), whole(&index));

    assert!(found.is_empty(), "the outside is not a hole: {found:?}");
}

/// A notch that opens to the outside is not a hole either.
#[test]
fn a_notch_that_opens_to_the_outside_is_not_a_hole() {
    // A C: the void inside it runs out through the opening on the right.
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
    ]);

    let (found, _) = walked(&index, &enclosed_rule(4_000, 0), whole(&index));

    assert!(found.is_empty(), "an open notch is not a hole: {found:?}");
}

/// An island inside a hole is layer and not void, so it does not count towards the hole's area.
///
/// Which is the whole of the islands-versus-holes split: the island is answered by the area rule
/// and the ring of void around it by this one.
#[test]
fn an_island_inside_a_hole_does_not_count_towards_the_holes_area() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
        rectangle(1, 80, 20, 20, 60),
        // A 20 by 20 island in the middle of the 60 by 60 hole.
        rectangle(1, 40, 40, 20, 20),
    ]);

    let (found, _) = walked(&index, &enclosed_rule(4_000, 0), whole(&index));

    assert_eq!(found.len(), 1, "the ring of void: {found:?}");
    assert_eq!(
        found[0].area().unwrap(),
        60 * 60 - 20 * 20,
        "the hole with the island in it taken off"
    );
}

/// The region size does not change what an enclosed-area rule finds.
///
/// Its reach is the rule's own area for the same reason the area rule's is: a connected component
/// of the complement spanning `n` units holds at least `n` square units, so a void reaching that
/// far past a region keeps the rule. The hole here is deliberately wider than several of the
/// region sides below.
#[test]
fn the_region_size_does_not_change_what_an_enclosed_area_rule_finds() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 500, 50),
        rectangle(1, 0, 450, 500, 50),
        rectangle(1, 0, 50, 50, 400),
        rectangle(1, 450, 50, 50, 400),
    ]);
    let over = whole(&index);

    for side in [0, 60, 137, 500, 100_000] {
        let (found, _) = walked(&index, &enclosed_rule(200_000, side), over);

        assert_eq!(found.len(), 1, "one hole at a side of {side}: {found:?}");
        assert_eq!(
            found[0].area().unwrap(),
            400 * 400,
            "the whole void at a side of {side}"
        );
    }
}

/// An enclosed-area rule measuring under two square units is refused.
#[test]
fn an_enclosed_area_rule_measuring_under_two_square_units_is_refused() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let top = index.cell_by_name("TOP").unwrap();
    let over = whole(&index);

    for area in [0, 1] {
        let refused =
            rectilis_index::findings::walk(&index, top, &enclosed_rule(area, 0), over, &mut |_| {
                rectilis_index::model::Control::Continue
            });
        match refused {
            Err(rectilis_index::findings::WalkError::AreaRuleTooSmall(n)) => assert_eq!(n, area),
            other => panic!("a rule of {area} square units should be refused: {other:?}"),
        }
    }
}

/// The name an enclosed-area rule gives itself says which layer's holes it is about.
#[test]
fn an_enclosed_area_rule_names_itself_by_its_layer_and_its_area() {
    assert_eq!(
        rectilis_index::findings::Rule::EnclosedArea {
            key: metal().into(),
            area: 4_000
        }
        .name(),
        "enclosed area 1/0:4000"
    );
}

/// Corner contact joins, for both area rules, and that is a convention rather than a discovery.
///
/// `Region::components` joins two rectangles whose closed ranges touch, so a pair meeting at a
/// single corner is one component. It is the same choice the spacing rule makes on the diagonal -
/// the projection convention, where a corner is not a gap - and it decides both of these answers:
/// two squares touching at a corner are one shape whose areas add, so they keep an area rule each
/// of them alone would break; and two voids pinched to a point are one void. An untested
/// convention is the one that moves under a refactor, so it is said out loud here.
#[test]
fn corner_contact_joins_for_both_area_rules() {
    // Two 100 by 100 squares meeting at one corner: 20,000 square units together.
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(1, 100, 100, 100, 100),
    ]);

    let (found, _) = walked(&index, &area_rule(15_000, 0), whole(&index));
    assert!(
        found.is_empty(),
        "joined at the corner they hold 20,000 and keep a rule of 15,000: {found:?}"
    );

    // And each alone breaks it, which is what makes the first assertion mean something.
    let (_dir2, one) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let (alone, _) = walked(&one, &area_rule(15_000, 0), whole(&one));
    assert_eq!(alone.len(), 1, "one square alone holds 10,000: {alone:?}");
}

fn perimeter_rule(perimeter: u64, region_side: u64) -> rectilis_index::findings::Walk {
    rectilis_index::findings::Walk {
        rule: "M1.P.1".into(),
        measure: rectilis_index::findings::Rule::Perimeter {
            key: metal().into(),
            perimeter,
        },
        region_side,
    }
}

/// A perimeter rule reports the shapes whose boundary is shorter than it, and carries the shape.
///
/// There is no such keyword in the public library-exchange format, which is the point: a minimum
/// perimeter is not a foundry constraint handed to a place-and-route tool the way a minimum area
/// is, it is an operation a rule deck performs on a layer. So it reads like the area rule - the
/// shape is what is wrong and the shape is the finding - and measures the boundary instead.
#[test]
fn a_perimeter_rule_reports_the_shapes_whose_boundary_is_shorter_than_it() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10, 10),     // a boundary of 40
        rectangle(1, 200, 0, 100, 100), // 400, which keeps the rule
        rectangle(1, 400, 0, 20, 30),   // 100
    ]);

    let (found, summary) = walked(&index, &perimeter_rule(200, 0), whole(&index));

    let mut lengths: Vec<u128> = found.iter().map(|f| f.perimeter()).collect();
    lengths.sort_unstable();
    assert_eq!(
        lengths,
        vec![40, 100],
        "the two small shapes, not the large one"
    );
    assert_eq!(summary.findings, 2);
    assert!(found.iter().all(|f| f.rule == "M1.P.1"));
}

/// The boundary is the merged shape's, not the sum of the drawn rectangles'.
///
/// Two abutting rectangles are one shape with one boundary, and the edge they share is inside it
/// rather than on it. Each 10 by 50 rectangle has a boundary of 120 on its own and would be
/// reported under a rule of 130; together they are a 20 by 50 shape whose boundary is 140 and
/// keeps it.
#[test]
fn a_perimeter_rule_measures_the_merged_shape_and_not_the_drawn_rectangles() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10, 50),
        rectangle(1, 10, 0, 10, 50),
    ]);

    let (found, _) = walked(&index, &perimeter_rule(130, 0), whole(&index));

    assert!(
        found.is_empty(),
        "one shape with a boundary of 140 keeps a rule of 130: {found:?}"
    );
}

/// A hole's ring is boundary, so it counts - which is the opposite of what a hole does to an area.
///
/// This is the one place the two rules of the same family disagree about the same shape. A frame
/// of 100 by 100 around a 60 by 60 hole holds 6,400 square units, *less* than the solid square,
/// but its boundary is 640, *more* than the solid square's 400. So a rule of 500 clears the frame
/// and reports the solid square, and an implementation that measured only the outline would have
/// them the other way around.
#[test]
fn a_perimeter_rule_counts_the_ring_of_a_hole() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
        rectangle(1, 80, 20, 20, 60),
        rectangle(1, 300, 0, 100, 100), // solid, a boundary of 400
    ]);

    let (found, _) = walked(&index, &perimeter_rule(500, 0), whole(&index));

    assert_eq!(found.len(), 1, "the solid square alone: {found:?}");
    assert_eq!(found[0].perimeter(), 400);
    assert_eq!(found[0].area().unwrap(), 100 * 100);
}

/// The region size does not change what a perimeter rule finds, and a chain is what proves it.
///
/// Ten 100 by 100 squares in a row are one shape 1,000 wide whose boundary is 2,200. A region 137
/// wide holds one and a bit of them, and the part it holds has a boundary of 474 - under a rule of
/// 1,100, so an implementation that measured the part would report a violation the layout does not
/// have. What stops it is the reach, and the reach of a perimeter rule is **half** its number: a
/// connected shape's boundary is at least twice its box's width plus height, so a shape spanning
/// 550 has a boundary of at least 1,100 and keeps the rule. The piece this region reads runs to
/// the edge of its halo, so it spans at least 550, so it keeps the rule - which is the answer the
/// whole chain gives.
#[test]
fn the_region_size_does_not_change_what_a_perimeter_rule_finds() {
    let squares: Vec<rectilis_oasis::Element> = (0..10)
        .map(|i| rectangle(1, i * 100, 0, 100, 100))
        .collect();
    let (_dir, index) = built(squares);
    let over = whole(&index);

    for side in [0, 137, 500, 100_000] {
        let (found, summary) = walked(&index, &perimeter_rule(1_100, side), over);

        assert!(
            found.is_empty(),
            "a boundary of 2,200 keeps a rule of 1,100, at a side of {side}: {found:?} over {} \
             regions",
            summary.regions
        );
    }
}

/// The same chain under a rule it does break is one finding carrying the whole of it.
#[test]
fn a_chain_that_breaks_a_perimeter_rule_is_one_finding_carrying_the_whole_of_it() {
    let squares: Vec<rectilis_oasis::Element> = (0..10)
        .map(|i| rectangle(1, i * 100, 0, 100, 100))
        .collect();
    let (_dir, index) = built(squares);
    let over = whole(&index);

    for side in [0, 137, 500, 100_000] {
        let (found, _) = walked(&index, &perimeter_rule(3_000, side), over);

        assert_eq!(found.len(), 1, "one finding at a side of {side}: {found:?}");
        assert_eq!(
            found[0].perimeter(),
            2 * (1_000 + 100),
            "the whole chain's boundary at a side of {side}"
        );
    }
}

/// A perimeter rule measuring under five units is refused, for its own reason.
///
/// The smallest shape this grid can hold is one unit by one, whose boundary is four, so a rule of
/// four or less is kept by everything there is and would report nothing. The area rules refuse
/// under two square units for the same kind of reason with a different number, so this says which.
#[test]
fn a_perimeter_rule_measuring_under_five_units_is_refused() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 100, 100)]);
    let top = index.cell_by_name("TOP").unwrap();
    let over = whole(&index);

    for perimeter in [0, 1, 4] {
        let refused = rectilis_index::findings::walk(
            &index,
            top,
            &perimeter_rule(perimeter, 0),
            over,
            &mut |_| rectilis_index::model::Control::Continue,
        );
        match refused {
            Err(rectilis_index::findings::WalkError::PerimeterRuleTooSmall(n)) => {
                assert_eq!(n, perimeter)
            }
            other => panic!("a rule of {perimeter} units should be refused: {other:?}"),
        }
    }
}

/// A perimeter rule reaches half its own number, which no other rule does.
///
/// Three rules reach by their own distance and two by their own area. This one reaches by half,
/// because the lemma it stands on gives two units of boundary for every unit of extent rather than
/// one: a connected shape's boundary is at least twice its box's width plus height. An odd number
/// rounds up, so the reach is never short of what the lemma needs.
#[test]
fn a_perimeter_rules_reach_is_half_its_own_number() {
    use rectilis_index::findings::Rule;
    for (perimeter, want) in [(200u64, 100u64), (201, 101), (5, 3), (1_100, 550)] {
        let rule = Rule::Perimeter {
            key: metal().into(),
            perimeter,
        };
        assert_eq!(rule.reach(), want, "the reach of a rule of {perimeter}");
    }
}

/// A perimeter rule names itself by its layer and its length.
#[test]
fn a_perimeter_rule_names_itself_by_its_layer_and_its_length() {
    assert_eq!(
        rectilis_index::findings::Rule::Perimeter {
            key: metal().into(),
            perimeter: 200,
        }
        .name(),
        "perimeter 1/0:200"
    );
}

/// A perimeter rule can be answered over part of a cell, by the same argument as an area rule's.
#[test]
fn a_perimeter_rule_can_be_answered_over_part_of_a_cell() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10, 10),
        // A boundary of 1,200, and it crosses the edge of the box below.
        rectangle(1, 400, 400, 300, 300),
    ]);
    let top = index.cell_by_name("TOP").unwrap();
    let part = rect(0, 0, 500, 500);

    let mut found = Vec::new();
    let summary = rectilis_index::findings::walk(
        &index,
        top,
        &perimeter_rule(200, 0),
        part,
        &mut |f: &rectilis_index::findings::Finding| {
            found.push(f.clone());
            rectilis_index::model::Control::Continue
        },
    )
    .expect("a perimeter rule answers over part of a cell");

    assert_eq!(found.len(), 1, "the small shape alone: {found:?}");
    assert_eq!(found[0].perimeter(), 40);
    assert_eq!(summary.over, part);
}

/// A sliver breaks an area rule and keeps a perimeter rule of the same number, which is why both
/// exist.
///
/// They look interchangeable and are not. An area ranks a shape by extent times width; a boundary
/// ranks it by extent, since a 1-wide shape's boundary is about twice its length. So the area rule
/// catches a long thin sliver that the perimeter rule clears, and a reader choosing between them
/// should be told that rather than left to find out.
#[test]
fn a_sliver_breaks_an_area_rule_and_keeps_a_perimeter_rule_of_the_same_number() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 1, 100)]);
    let over = whole(&index);

    let (by_area, _) = walked(&index, &area_rule(200, 0), over);
    let (by_perimeter, _) = walked(&index, &perimeter_rule(200, 0), over);

    assert_eq!(
        by_area.len(),
        1,
        "100 square units is under 200: {by_area:?}"
    );
    assert!(
        by_perimeter.is_empty(),
        "a boundary of 202 is not under 200: {by_perimeter:?}"
    );
}

/// A boundary exactly as long as the rule keeps it, because the rule is "shorter than".
///
/// Worth its own test rather than left to the arithmetic of another: a deck's number is a minimum
/// a shape is allowed to have, so a shape that has exactly it is allowed. A 10 by 10 shape has a
/// boundary of 40, which a rule of 40 clears and a rule of 41 reports.
#[test]
fn a_boundary_exactly_as_long_as_the_perimeter_rule_keeps_it() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 10, 10)]);
    let over = whole(&index);

    let (exact, _) = walked(&index, &perimeter_rule(40, 0), over);
    let (over_by_one, _) = walked(&index, &perimeter_rule(41, 0), over);

    assert!(
        exact.is_empty(),
        "a boundary of 40 keeps a rule of 40: {exact:?}"
    );
    assert_eq!(
        over_by_one.len(),
        1,
        "and breaks a rule of 41: {over_by_one:?}"
    );
}

// ---------------------------------------------------------------------------------------
// What a region may report: only what it was read widely enough to know.
// ---------------------------------------------------------------------------------------

/// A long rail is judged with the pad on it, however far from the pad a region sits.
///
/// The query answers with every shape that meets the halo, whole, so the rail reaches every
/// region and the pad only those near it. A region far from the pad judges the rail without it,
/// and the part of the rail under the pad is narrow there - which joined the two real violations
/// on either side into one finding the whole length of the rail.
#[test]
fn a_long_rail_is_judged_with_the_pad_beyond_a_regions_halo() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 10_000, 20),
        rectangle(1, 6000, 20, 1000, 280),
    ]);
    let over = whole(&index);

    for side in [0, 300, 1000, 4096, 20_000] {
        let walk = measuring(
            Rule::Width {
                key: layer(1).into(),
                width: 30,
            },
            side,
        );
        let (found, _) = walked(&index, &walk, over);

        let boxes: Vec<Option<Rect>> = found.iter().map(Finding::bbox).collect();
        assert_eq!(
            boxes,
            vec![Some(rect(0, 0, 6000, 20)), Some(rect(7000, 0, 10_000, 20))],
            "the rail either side of the pad, at a side of {side}"
        );
    }
}

/// An inner rail is judged against the whole of the layer enclosing it, however far from the
/// wider half of that layer a region sits.
///
/// The enclosing layer is two abutting shapes, the left one too thin to keep the rule and the
/// right one wide enough. A region that reads the rail but not the right-hand shape judged the
/// right half of the rail as not enclosed at all.
#[test]
fn an_enclosure_is_judged_against_an_enclosing_shape_beyond_a_regions_halo() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 1000, 10_000, 20),
        rectangle(2, -50, 950, 5050, 80),
        rectangle(2, 5000, 950, 5050, 120),
    ]);
    let over = whole(&index);

    for side in [0, 300, 1000, 4096, 20_000] {
        let walk = measuring(
            Rule::Enclosure {
                key: layer(1).into(),
                by: layer(2).into(),
                enclosure: 40,
            },
            side,
        );
        let (found, _) = walked(&index, &walk, over);

        let boxes: Vec<Option<Rect>> = found.iter().map(Finding::bbox).collect();
        assert_eq!(
            boxes,
            vec![Some(rect(0, 1000, 5040, 1020))],
            "the rail where the thin shape is, and 40 into the wide one, at a side of {side}"
        );
    }
}

/// A finding as the set of points it covers, read the way a waiver and a comparison read it, so
/// two walks can be compared however their rings were drawn.
///
/// Held first to a reading that shares no code with the engine: were that reading wrong, both
/// walks would be read wrong alike and still agree.
fn covered(finding: &Finding) -> Vec<Rect> {
    let read = rectilis_geom::Region::from_rings(&finding.piece).expect("a finding is rectilinear");
    assert_eq!(read.area(), odd_area(&finding.piece), "{finding:?}");
    read.rects().to_vec()
}

/// The area an odd number of `rings` go round, cell by cell of the grid their corners make, by
/// counting the vertical edges to the right of each cell's middle.
fn odd_area(rings: &[Polygon]) -> u128 {
    let corners = || rings.iter().flat_map(|ring| ring.points.iter());
    let grid = |mut at: Vec<i64>| {
        at.sort_unstable();
        at.dedup();
        at
    };
    let xs = grid(corners().map(|p| p.x).collect());
    let ys = grid(corners().map(|p| p.y).collect());
    let uprights: Vec<(i64, i64, i64)> = rings
        .iter()
        .flat_map(|ring| {
            let n = ring.points.len();
            (0..n).map(move |i| (ring.points[i], ring.points[(i + 1) % n]))
        })
        .filter(|(a, b)| a.x == b.x)
        .map(|(a, b)| (a.x, a.y.min(b.y), a.y.max(b.y)))
        .collect();
    let mut area = 0;
    for x in xs.windows(2) {
        for y in ys.windows(2) {
            // Doubled, so the middle of a cell is on the grid.
            let (mx, my) = (x[0] + x[1], y[0] + y[1]);
            let crossed = uprights
                .iter()
                .filter(|&&(at, low, high)| 2 * at > mx && 2 * low < my && my < 2 * high)
                .count();
            if crossed % 2 == 1 {
                area += (x[1] - x[0]) as u128 * (y[1] - y[0]) as u128;
            }
        }
    }
    area
}

/// A small generator, so the layouts are the same on every run and on every machine.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Long rails with pads and stubs on them, and an enclosing layer drawn as abutting pieces, with
/// clusters of small shapes scattered among them.
///
/// The geometry is chosen against the mechanism: what a region reads is every shape meeting its
/// halo, whole, so the shapes that expose a wrong locality argument are long ones whose
/// neighbours lie beyond some region's halo. A layout of small separate shapes alone reads the
/// same in every region and would pass whatever the walk did. The clusters are what put a narrow
/// gap and a shape too small for the area rules across the edge of a box, and the small frames
/// put a void too small for the enclosed-area rule there, and give the width, area and perimeter
/// rules findings with a hole in them.
fn rails(seed: u64) -> Vec<rectilis_oasis::Element> {
    let mut rng = Lcg(seed);
    let mut out = Vec::new();
    for _ in 0..6 {
        let x = rng.below(1500) as i64;
        let y = rng.below(1500) as i64;
        let long = 400 + rng.below(1600);
        let thin = 10 + rng.below(40);
        let across = rng.below(2) == 0;
        let (w, h) = if across { (long, thin) } else { (thin, long) };
        out.push(rectangle(1, x, y, w, h));
        for _ in 0..rng.below(4) {
            let at = rng.below(long) as i64;
            let size = 10 + rng.below(150);
            let (px, py) = if across {
                (x + at, y + thin as i64)
            } else {
                (x + thin as i64, y + at)
            };
            out.push(rectangle(1, px, py, size, size));
        }
        // The enclosing layer in two pieces that abut along the rail, of different margins.
        let split = rng.below(long);
        let (near, far) = (10 + rng.below(40), 10 + rng.below(40));
        if across {
            out.push(rectangle(2, x - 20, y - 30, split + 20, thin + 30 + near));
            out.push(rectangle(
                2,
                x + split as i64,
                y - 30,
                long - split + 20,
                thin + 30 + far,
            ));
        } else {
            out.push(rectangle(2, x - 30, y - 20, thin + 30 + near, split + 20));
            out.push(rectangle(
                2,
                x - 30,
                y + split as i64,
                thin + 30 + far,
                long - split + 20,
            ));
        }
    }
    for _ in 0..24 {
        let x = rng.below(2000) as i64;
        let y = rng.below(2000) as i64;
        for _ in 0..3 {
            let (dx, dy) = (rng.below(120) as i64, rng.below(120) as i64);
            out.push(rectangle(
                1,
                x + dx,
                y + dy,
                10 + rng.below(50),
                10 + rng.below(50),
            ));
        }
    }
    for _ in 0..16 {
        let (x, y) = (rng.below(2000) as i64, rng.below(2000) as i64);
        let wall = 10 + rng.below(20);
        let void = 20 + rng.below(30);
        let side = void + 2 * wall;
        let (far, inner) = ((side - wall) as i64, wall as i64);
        out.push(rectangle(1, x, y, side, wall));
        out.push(rectangle(1, x, y + far, side, wall));
        out.push(rectangle(1, x, y + inner, wall, void));
        out.push(rectangle(1, x + far, y + inner, wall, void));
    }
    out
}

/// Every rule finds the same violations whatever the region side, on layouts made to tempt a
/// region into judging a shape it has read only part of the neighbourhood of.
///
/// The sides divide neither the area nor each other, and one is a single region, which is the
/// answer the others are held to. Each layout is walked whole and over a box that cuts through
/// it, and over the box the answer is the whole layout's cut to the box: past its edge no region
/// is exact, which is where an answer that ran on changed with the side.
#[test]
fn every_rule_finds_the_same_violations_whatever_the_region_side() {
    // Per rule, about half of what the layouts give: findings that reach the edge of the box,
    // and findings with a hole, which a reading that filled holes would get wrong. A clearance
    // and a void seldom have a hole here, and are held to none.
    const CROSSING: [usize; 6] = [6, 20, 20, 6, 3, 10];
    const HOLED: [usize; 6] = [0, 50, 50, 10, 0, 40];
    let rules = [
        Rule::Space {
            key: layer(1).into(),
            space: 40,
        },
        Rule::Width {
            key: layer(1).into(),
            width: 40,
        },
        Rule::Enclosure {
            key: layer(1).into(),
            by: layer(2).into(),
            enclosure: 30,
        },
        Rule::Area {
            key: layer(1).into(),
            area: 3000,
        },
        Rule::EnclosedArea {
            key: layer(1).into(),
            area: 3000,
        },
        Rule::Perimeter {
            key: layer(1).into(),
            perimeter: 600,
        },
    ];
    let sorted = |mut pieces: Vec<Vec<Rect>>| {
        pieces.sort_by_key(|piece| piece.iter().map(|r| (r.min.x, r.min.y)).min());
        pieces
    };
    let mut crossing = [0; 6];
    let mut holed = [0; 6];
    for seed in 1..=8 {
        let (_dir, index) = built(rails(seed));
        let all = whole(&index);
        let part = rect(
            all.min.x + 311,
            all.min.y + 263,
            all.max.x - 287,
            all.max.y - 349,
        );
        for (m, measure) in rules.iter().enumerate() {
            let answer = |over: Rect, side: u64| {
                let (found, _) = walked(&index, &measuring(measure.clone(), side), over);
                sorted(found.iter().map(covered).collect())
            };
            let (found, _) = walked(&index, &measuring(measure.clone(), 1 << 40), all);
            let one = sorted(found.iter().map(covered).collect());
            holed[m] += found
                .iter()
                .filter(|f| f.piece.iter().any(|ring| ring.area2() < 0))
                .count();
            let polygons: Vec<Polygon> = one
                .iter()
                .flatten()
                .map(|r| rect_poly(r.min.x, r.min.y, r.max.x, r.max.y))
                .collect();
            let cut = boolean(&polygons, &[], BoolOp::Or)
                .expect("rectangles")
                .clipped(&part)
                .components()
                .iter()
                .map(|piece| {
                    rectilis_geom::Region::from_rings(&piece.rings())
                        .expect("rectilinear")
                        .rects()
                        .to_vec()
                })
                .collect();
            let in_part = sorted(cut);
            let edge = |r: &Rect| {
                r.min.x == part.min.x
                    || r.max.x == part.max.x
                    || r.min.y == part.min.y
                    || r.max.y == part.max.y
            };
            crossing[m] += in_part
                .iter()
                .filter(|piece| piece.iter().any(edge))
                .count();
            for side in [0, 173, 419, 1009] {
                assert_eq!(
                    answer(all, side),
                    one,
                    "{} on seed {seed} at a side of {side}",
                    measure.name()
                );
                assert_eq!(
                    answer(part, side),
                    in_part,
                    "{} on seed {seed} over {part:?} at a side of {side}",
                    measure.name()
                );
            }
        }
    }
    for (m, measure) in rules.iter().enumerate() {
        assert!(
            crossing[m] >= CROSSING[m] && holed[m] >= HOLED[m],
            "{}: {} findings reach the edge of the box and {} have a hole",
            measure.name(),
            crossing[m],
            holed[m]
        );
    }
}

/// A frame with a square sitting in its corner, and an island in the hole that touches that square
/// at one corner, so frame, square and island are one piece with three rings: the outline, the
/// hole, and the island's own outline lying inside the hole.
fn frame_with_an_island(island: bool) -> Vec<rectilis_oasis::Element> {
    let mut out = vec![
        rectangle(1, 0, 0, 100, 20),
        rectangle(1, 0, 80, 100, 20),
        rectangle(1, 0, 20, 20, 60),
        rectangle(1, 80, 20, 20, 60),
        rectangle(1, 20, 20, 20, 20),
    ];
    if island {
        out.push(rectangle(1, 40, 40, 20, 20));
    }
    out
}

fn piece_of_the_frame(island: bool) -> (tempfile::TempDir, Finding) {
    let (dir, index) = built(frame_with_an_island(island));
    let (found, _) = walked(&index, &area_rule(1_000_000, 0), whole(&index));
    assert_eq!(found.len(), 1, "one piece: {found:?}");
    (dir, found.into_iter().next().unwrap())
}

/// An island inside a hole is part of the piece, wherever its ring sits in the list.
///
/// An island's outline lies inside the piece's own outline, so a reading that calls any ring
/// inside an earlier one a hole took the island for one. A waiver drawn without the island then
/// covered the finding, hiding the island, and a comparison with the layout the island was removed
/// from said nothing had changed.
#[test]
fn an_island_inside_a_hole_is_part_of_the_finding() {
    let (_with, finding) = piece_of_the_frame(true);
    let (_without, bare) = piece_of_the_frame(false);
    assert_eq!(
        finding.piece.len(),
        2,
        "the outline, and the hole walked round the island through the corner they share"
    );
    assert_eq!(finding.area().unwrap(), 7200);
    assert_eq!(bare.area().unwrap(), 6800);

    let mut set = Waivers::new(vec![Waiver {
        rule: None,
        scope: None,
        piece: bare.piece.clone(),
        tolerance: 0,
        decider: None,
        reason: None,
        date: None,
    }])
    .expect("prepared");
    assert_eq!(
        set.covering(&finding).expect("the geometry"),
        None,
        "a waiver without the island leaves the island standing"
    );

    let groups = compared(
        std::slice::from_ref(&bare),
        std::slice::from_ref(&finding),
        0,
    );
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].change, Change::Changed, "the island was added");
}

/// A waiver written by hand may list its hole before its outline, and the hole is still a hole.
#[test]
fn a_waiver_may_list_its_hole_first() {
    let frame = Waiver {
        rule: None,
        scope: None,
        piece: vec![rect_poly(100, 100, 200, 200), rect_poly(0, 0, 300, 300)],
        tolerance: 0,
        decider: None,
        reason: None,
        date: None,
    };
    let mut set = Waivers::new(vec![frame]).expect("prepared");

    let inside_the_hole = set
        .covering(&finding("S.1", 120, 120, 180, 180))
        .expect("the geometry");
    let on_the_frame = set
        .covering(&finding("S.1", 10, 10, 50, 50))
        .expect("the geometry");

    assert!(inside_the_hole.is_none(), "the hole is not waived");
    assert!(on_the_frame.is_some());
}

/// Rings that overlap without one holding the other are refused, by waiver and by ring, as is the
/// same ring twice. Nested rings and rings that only touch are a boundary and are read.
#[test]
fn a_waiver_whose_rings_overlap_is_refused() {
    let with = |piece: Vec<Polygon>| Waiver {
        rule: None,
        scope: None,
        piece,
        tolerance: 0,
        decider: None,
        reason: None,
        date: None,
    };
    let refused = |piece: Vec<Polygon>| {
        Waivers::new(vec![waiver(None, 0, 0, 0, 10, 10), with(piece)]).map(|_| ())
    };
    let crossed = vec![
        rect_poly(500, 0, 520, 10),
        rect_poly(0, 0, 150, 600),
        rect_poly(100, 0, 300, 600),
    ];
    let twice = vec![rect_poly(0, 0, 300, 300), rect_poly(0, 0, 300, 300)];
    assert_eq!(
        refused(crossed),
        Err(WaiverError::Overlapping {
            at: 1,
            rings: [1, 2]
        })
    );
    assert_eq!(
        refused(twice),
        Err(WaiverError::Overlapping {
            at: 1,
            rings: [0, 1]
        })
    );

    let (_dir, island) = piece_of_the_frame(true);
    for read in [
        vec![rect_poly(100, 100, 200, 200), rect_poly(0, 0, 300, 300)],
        vec![rect_poly(0, 0, 100, 100), rect_poly(100, 0, 200, 100)],
        vec![rect_poly(0, 0, 100, 100), rect_poly(0, 0, 50, 100)],
        island.piece,
    ] {
        assert_eq!(refused(read.clone()), Ok(()), "{read:?}");
    }
}

/// A finding's area is the area its rings go round by parity, whatever order they come in and
/// whichever way each runs, which is how a waiver and a comparison read the same rings.
#[test]
fn a_findings_area_does_not_depend_on_the_order_or_direction_of_its_rings() {
    let (_dir, finding) = piece_of_the_frame(true);
    let mut reversed = finding.clone();
    reversed.piece.reverse();
    let mut turned = finding.clone();
    for ring in &mut turned.piece {
        ring.points.reverse();
    }

    for one in [&finding, &reversed, &turned] {
        assert_eq!(one.area(), Ok(7200), "{one:?}");
    }
}
/// A clearance violation reaching past the box is reported as far as the box, at every region
/// side.
///
/// The gap between the two rectangles runs up past the top of the box, where it meets the gap
/// under the polygon above them. Past the box no region is exact - each sees its own halo's worth
/// of the gap and no more - so what reached the report there depended on which halos happened to
/// cover it, and a side of 250 gave a box 10 units shorter than the others did.
#[test]
fn a_spacing_finding_stops_at_the_box_whatever_the_region_side() {
    let (_dir, index) = built(vec![
        rectangle(1, 80, 900, 120, 120),
        rectangle(1, 220, 900, 80, 120),
        rectilis_oasis::Element::Polygon(rectilis_oasis::Polygon {
            layer: 1,
            datatype: 0,
            points: vec![
                Point::new(80, 1045),
                Point::new(650, 1045),
                Point::new(650, 990),
                Point::new(700, 990),
                Point::new(700, 1060),
                Point::new(80, 1060),
            ],
            repetition: None,
            properties: vec![],
        }),
    ]);
    let over = rect(0, 0, 1000, 1000);

    for side in [1 << 40, 0, 500, 333, 250] {
        let (found, _) = walked(&index, &rule(40, side), over);

        let boxes: Vec<Option<Rect>> = found.iter().map(Finding::bbox).collect();
        let area: u128 = found.iter().map(|f| f.area().unwrap()).sum();
        assert_eq!(
            (boxes, area),
            (vec![Some(rect(200, 900, 220, 1000))], 2000),
            "the gap between the rectangles up to the top of the box, at a side of {side}"
        );
    }
}
