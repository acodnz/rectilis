// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reading and writing another tool's check results.
//!
//! Every report database in this file is written by hand here, from the format's public
//! description only (see `PROVENANCE.md`). None was written by another tool; a real run of the
//! open sky130 deck is not one of these tests.
#![cfg(feature = "results")]

use rectilis_geom::{Point, Polygon};
use rectilis_index::findings::{
    Change, Finding, Flag, Review, ReviewLog, append_review, append_unreviewed, compare,
    read_review_file, read_reviews, read_waivers, review_key, review_lines,
};
use rectilis_index::results::{
    ReadLimits, ReadOptions, Results, ResultsError, WriteOptions, category_path, category_text,
    counts, parse, um_text, write,
};

const UM: f64 = 0.001;

fn options() -> ReadOptions {
    ReadOptions {
        um_per_dbu: UM,
        limits: ReadLimits::default(),
    }
}

/// Hand-written from the public description: nested categories, a name with a dot in it, a cell
/// variant, an item outside the top, a box, a polygon with a hole, an edge, a path, a value of a
/// kind the description names without spelling, two values on one item, and an item of text only.
const DATABASE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<report-database>
 <description>hand-written test run</description>
 <original-file>chip.gds</original-file>
 <generator>a checker, run 7</generator>
 <top-cell>TOP</top-cell>
 <tags>
  <tag><name>waived</name></tag>
  <tag><name>important</name></tag>
 </tags>
 <categories>
  <category>
   <name>metal1</name>
   <description>first metal</description>
   <categories>
    <category><name>m1.1</name><description>width</description></category>
    <category><name>m1.2</name><description>space</description></category>
   </categories>
  </category>
  <category><name>density</name></category>
  <category><name>never broken</name></category>
 </categories>
 <cells>
  <cell><name>TOP</name><variant/></cell>
  <cell><name>INV</name><variant>1</variant></cell>
 </cells>
 <items>
  <item>
   <tags/>
   <category>metal1.'m1.1'</category>
   <cell>TOP</cell>
   <visited>false</visited>
   <multiplicity>1</multiplicity>
   <values><value>box: (0.1,0.2;0.25,0.3)</value></values>
  </item>
  <item>
   <tags>important</tags>
   <category>metal1.'m1.1'</category>
   <cell>TOP</cell>
   <visited>true</visited>
   <multiplicity>1</multiplicity>
   <comment>fix first</comment>
   <values>
    <value>text: 'width 0.12 &lt; 0.14'</value>
    <value>polygon: (0,0;1,0;1,1;0,1/0.25,0.25;0.25,0.75;0.75,0.75;0.75,0.25)</value>
   </values>
  </item>
  <item>
   <tags>waived</tags>
   <category>metal1."m1.2"</category>
   <cell>INV:1</cell>
   <visited>true</visited>
   <multiplicity>1</multiplicity>
   <comment>agreed with the foundry</comment>
   <values><value>edge: (2,2;2,3)</value></values>
  </item>
  <item>
   <tags/>
   <category>metal1.'m1.2'</category>
   <cell>TOP</cell>
   <visited>true</visited>
   <multiplicity>1</multiplicity>
   <values><value>path: (5,5;6,5) w=0.2 bx=0 ex=0 r=false</value></values>
  </item>
  <item>
   <tags/>
   <category>metal1.'m1.2'</category>
   <cell>TOP</cell>
   <visited>false</visited>
   <multiplicity>1</multiplicity>
   <values><value>edge-pair: (10,10;11,10)|(11,10.5;10,10.5)</value></values>
  </item>
  <item>
   <tags/>
   <category>density</category>
   <cell>TOP</cell>
   <visited>false</visited>
   <multiplicity>1</multiplicity>
   <values>
    <value>box: (20,20;21,21)</value>
    <value>box: (20.5,20;22,21)</value>
   </values>
  </item>
  <item>
   <tags/>
   <category>density</category>
   <cell/>
   <visited>false</visited>
   <multiplicity>1</multiplicity>
   <values><value>text: 'density checked in 12 windows'</value></values>
  </item>
 </items>
</report-database>
"#;

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Polygon {
    Polygon {
        points: vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ],
    }
}

fn path(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_database_is_read_into_its_tree_with_every_count() {
    let run = parse(DATABASE, &options()).unwrap();
    assert_eq!(run.top.as_deref(), Some("TOP"));
    assert_eq!(run.generator.as_deref(), Some("a checker, run 7"));
    assert_eq!(
        counts(&run.findings),
        vec![
            (path(&["metal1", "m1.1"]), 2),
            (path(&["metal1", "m1.2"]), 3),
            (path(&["density"]), 1),
        ]
    );
    assert_eq!(run.without_geometry, vec![(path(&["density"]), 1)]);
    let declared: Vec<Vec<String>> = run.categories.iter().map(|c| c.path.clone()).collect();
    assert_eq!(
        declared,
        vec![
            path(&["metal1"]),
            path(&["metal1", "m1.1"]),
            path(&["metal1", "m1.2"]),
            path(&["density"]),
            path(&["never broken"]),
        ]
    );

    let f = &run.findings;
    assert_eq!(f[0].rule, "m1.1");
    assert_eq!(f[0].category, path(&["metal1"]));
    assert_eq!(
        f[0].cell, None,
        "an item in the top cell is a finding with no cell"
    );
    assert_eq!(f[0].source.as_deref(), Some("a checker, run 7"));
    assert_eq!(f[0].piece, vec![rect(100, 200, 250, 300)]);
    assert_eq!(f[1].piece.len(), 2, "the outline and its hole");
    assert_eq!(f[1].area().unwrap(), 1_000_000 - 250_000);
    assert_eq!(
        f[2].cell.as_deref(),
        Some("INV"),
        "the variant is not part of the name"
    );
    assert_eq!(
        f[2].piece,
        vec![rect(2000, 2000, 2001, 3000)],
        "an edge is the box it spans, a side of no width given one unit"
    );
    assert_eq!(
        f[3].piece,
        vec![rect(4900, 4900, 6100, 5100)],
        "a path is its centre line's box grown by half its width"
    );
    assert_eq!(
        f[4].piece,
        vec![rect(10_000, 10_000, 11_000, 10_500)],
        "a value of an unspelt kind is the box of its points"
    );
    assert_eq!(
        f[5].area().unwrap(),
        2_000_000,
        "two values are their union"
    );

    let flags: Vec<(String, Flag, Option<&str>)> = run
        .reviews
        .iter()
        .map(|r| (r.finding.rule.clone(), r.flag, r.note.as_deref()))
        .collect();
    assert_eq!(
        flags,
        vec![
            ("m1.1".to_string(), Flag::Important, Some("fix first")),
            (
                "m1.2".to_string(),
                Flag::Waived,
                Some("agreed with the foundry")
            ),
            ("m1.2".to_string(), Flag::Visited, None),
        ]
    );
}

#[test]
fn reading_what_was_written_from_a_database_is_the_identity() {
    let run = parse(DATABASE, &options()).unwrap();
    let text = write(&run, &WriteOptions { um_per_dbu: UM }).unwrap();
    let again = parse(&text, &options()).unwrap();
    assert_eq!(again.findings, run.findings);
    assert_eq!(again.reviews, run.reviews);
    assert_eq!(again.top, run.top);
    assert_eq!(again.generator, run.generator);
    assert_eq!(again.description, run.description);
    assert_eq!(again.original_file, run.original_file);
    assert_eq!(again.categories, run.categories);
    // And writing the second reading gives the same bytes as writing the first.
    assert_eq!(
        write(&again, &WriteOptions { um_per_dbu: UM }).unwrap(),
        text
    );
}

/// A small deterministic generator, so a failure names the seed that made it.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Findings as this engine's checks write them: rectangles, rectangles with a hole, L shapes,
/// with negative and large coordinates, in and out of a category, some in another cell.
fn own_findings(seed: u64, n: usize) -> Vec<Finding> {
    let mut rng = Lcg(seed);
    (0..n)
        .map(|i| {
            let x = rng.below(2_000_000_000) as i64 - 1_000_000_000;
            let y = rng.below(2_000_000_000) as i64 - 1_000_000_000;
            let w = 4 + rng.below(5000) as i64;
            let h = 4 + rng.below(5000) as i64;
            let piece = match rng.below(3) {
                0 => vec![rect(x, y, x + w, y + h)],
                1 => vec![
                    rect(x, y, x + w, y + h),
                    Polygon {
                        // A hole, clockwise, inside.
                        points: vec![
                            Point::new(x + 1, y + 1),
                            Point::new(x + 1, y + h - 1),
                            Point::new(x + w - 1, y + h - 1),
                            Point::new(x + w - 1, y + 1),
                        ],
                    },
                ],
                _ => vec![Polygon {
                    points: vec![
                        Point::new(x, y),
                        Point::new(x + w, y),
                        Point::new(x + w, y + h / 2),
                        Point::new(x + w / 2, y + h / 2),
                        Point::new(x + w / 2, y + h),
                        Point::new(x, y + h),
                    ],
                }],
            };
            let mut f = Finding::new(format!("space 1/0:{}", 50 + i % 3), piece);
            if i % 4 == 1 {
                f.category = path(&["group.with.dots", "inner"]);
            }
            if i % 5 == 2 {
                f.cell = Some(format!("cell_{}", i % 2));
            }
            f
        })
        .collect()
}

#[test]
fn reading_written_findings_is_the_identity() {
    for (seed, um) in [(1, 0.001), (2, 0.0005), (3, 0.00025), (4, 1.0), (5, 0.01)] {
        let findings = own_findings(seed, 300);
        let reviews: Vec<Review> = findings
            .iter()
            .step_by(7)
            .enumerate()
            .map(|(i, f)| Review {
                finding: f.clone(),
                flag: [Flag::Visited, Flag::Important, Flag::Waived][i % 3],
                note: (i % 2 == 0).then(|| format!("note <{i}> & 'quoted'")),
                decider: None,
                date: None,
            })
            .collect();
        let run = Results {
            description: "own run".into(),
            top: Some("TOP".into()),
            findings: findings.clone(),
            reviews: reviews.clone(),
            ..Results::default()
        };
        let text = write(&run, &WriteOptions { um_per_dbu: um }).unwrap();
        let back = parse(
            &text,
            &ReadOptions {
                um_per_dbu: um,
                limits: ReadLimits::default(),
            },
        )
        .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert_eq!(back.findings, findings, "seed {seed}, unit {um}");
        assert_eq!(back.reviews, reviews, "seed {seed}, unit {um}");
    }
}

#[test]
fn an_imported_run_compared_with_itself_is_unchanged_everywhere() {
    let run = parse(DATABASE, &options()).unwrap();
    let groups = compare(&run.findings, &run.findings, 0).unwrap();
    assert!(groups.iter().all(|g| g.change == Change::Unchanged));
    // Every finding is in one place, the same on both sides. The box of `m1.1` lies on the
    // polygon's outline, so those two are one place: five places for six findings.
    assert_eq!(groups.len(), 5);
    let mut seen: Vec<usize> = groups.iter().flat_map(|g| g.before.clone()).collect();
    seen.sort_unstable();
    assert_eq!(seen, (0..run.findings.len()).collect::<Vec<_>>());
    assert!(groups.iter().all(|g| g.before == g.after));

    // The same rule name under two groups is two rules: nothing of one is matched to the other.
    // The waived edge is a place on its own, so moving it leaves one place fixed and one new.
    let mut moved = run.findings.clone();
    moved[2].category = path(&["metal2"]);
    let groups = compare(&run.findings, &moved, 0).unwrap();
    let changes: Vec<Change> = groups.iter().map(|g| g.change).collect();
    assert_eq!(changes.iter().filter(|c| **c == Change::New).count(), 1);
    assert_eq!(changes.iter().filter(|c| **c == Change::Fixed).count(), 1);
}

#[test]
fn a_waived_review_line_is_a_waiver_and_the_others_are_not() {
    let run = parse(DATABASE, &options()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("run.review.jsonl");
    std::fs::write(&file, review_lines(&run.reviews)).unwrap();

    assert_eq!(read_reviews(&file).unwrap(), run.reviews);
    let mut waivers = read_waivers(&file).unwrap();
    assert_eq!(waivers.len(), 1, "only the waived line waives");
    let w = waivers.at(0).clone();
    assert_eq!(w.rule.as_deref(), Some("m1.2"));
    assert_eq!(w.reason.as_deref(), Some("agreed with the foundry"));
    assert_eq!(waivers.covering(&run.findings[2]).unwrap(), Some(0));
    assert_eq!(waivers.covering(&run.findings[1]).unwrap(), None);
}

#[test]
fn the_review_key_is_the_finding_not_how_it_was_written() {
    let one = Finding::new("r", vec![rect(0, 0, 10, 10), rect(20, 20, 30, 30)]);
    let mut other = one.clone();
    other.piece.reverse();
    other.piece[0].points.reverse();
    other.piece[1].points.rotate_left(2);
    let first = other.piece[1].points[0];
    other.piece[1].points.push(first);
    other.source = Some("elsewhere".into());
    assert_eq!(review_key(&one), review_key(&other));

    let mut moved = one.clone();
    moved.piece[0].points[2].x += 1;
    assert_ne!(review_key(&one), review_key(&moved));
    let mut renamed = one.clone();
    renamed.rule = "s".into();
    assert_ne!(review_key(&one), review_key(&renamed));
    let mut grouped = one.clone();
    grouped.category = path(&["g"]);
    assert_ne!(review_key(&one), review_key(&grouped));
    let mut celled = one.clone();
    celled.cell = Some("A".into());
    assert_ne!(review_key(&one), review_key(&celled));
}

#[test]
fn a_review_line_whose_key_disagrees_is_refused_and_a_later_line_wins() {
    let f = Finding::new("r", vec![rect(0, 0, 10, 10)]);
    let review = |flag| Review {
        finding: f.clone(),
        flag,
        note: None,
        decider: Some("me".into()),
        date: Some("2026-11-28".into()),
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    let lines = review_lines(&[review(Flag::Visited), review(Flag::Waived)]);
    std::fs::write(&file, &lines).unwrap();
    assert_eq!(read_reviews(&file).unwrap(), vec![review(Flag::Waived)]);

    let edited = lines.replacen("[10,10]", "[10,11]", 1);
    std::fs::write(&file, edited).unwrap();
    let e = read_reviews(&file).unwrap_err().to_string();
    assert!(e.contains(":1:") && e.contains("key"), "{e}");
}

#[test]
fn category_paths_are_written_so_they_read_back() {
    for names in [
        path(&["a"]),
        path(&["a", "b.c"]),
        path(&["it's.here", "x"]),
        path(&["'starts", "ends'"]),
        path(&[" padded "]),
        path(&[""]),
    ] {
        let text = category_text(&names).unwrap();
        assert_eq!(category_path(&text).unwrap(), names, "{text}");
    }
    assert!(category_text(&path(&["both ' and \" and ."])).is_err());
    assert!(category_path("'open").is_err());
    assert!(category_path("'a'b").is_err());
    assert!(category_path("").is_err());
}

#[test]
fn micrometres_are_written_exactly() {
    assert_eq!(um_text(1234, 0.001), "1.234");
    assert_eq!(um_text(-5, 0.001), "-0.005");
    assert_eq!(um_text(1000, 0.001), "1");
    assert_eq!(um_text(0, 0.001), "0");
    assert_eq!(um_text(i64::MIN + 1, 0.001), "-9223372036854775.807");
    assert_eq!(um_text(3, 1.0), "3");
    assert_eq!(um_text(3, 0.00025), "0.00075");
}

fn refused(text: &str, limits: ReadLimits) -> ResultsError {
    parse(
        text,
        &ReadOptions {
            um_per_dbu: UM,
            limits,
        },
    )
    .expect_err("refused")
}

#[test]
fn each_limit_refuses_what_passes_it_and_names_it() {
    let base = ReadLimits::default();
    let over = |e: ResultsError| e.limit().map(|l| l.name);
    assert_eq!(
        over(refused(DATABASE, ReadLimits { bytes: 100, ..base })),
        Some("bytes")
    );
    assert_eq!(
        over(refused(DATABASE, ReadLimits { nodes: 50, ..base })),
        Some("nodes")
    );
    assert_eq!(
        over(refused(DATABASE, ReadLimits { items: 6, ..base })),
        Some("items")
    );
    assert_eq!(
        over(refused(DATABASE, ReadLimits { depth: 1, ..base })),
        Some("category_depth")
    );
    assert_eq!(
        over(refused(DATABASE, ReadLimits { points: 7, ..base })),
        Some("points")
    );
    // At each limit exactly, the same file reads.
    let items = DATABASE.matches("<item>").count() as u64;
    for limits in [
        ReadLimits {
            bytes: DATABASE.len() as u64,
            ..base
        },
        ReadLimits { items, ..base },
        ReadLimits { depth: 2, ..base },
        ReadLimits { points: 8, ..base },
    ] {
        parse(
            DATABASE,
            &ReadOptions {
                um_per_dbu: UM,
                limits,
            },
        )
        .unwrap();
    }
}

#[test]
fn hostile_and_malformed_files_are_refused_with_a_line() {
    let base = ReadLimits::default();
    // An entity that would expand: a document type declaration is not read at all.
    let laughs = "<?xml version=\"1.0\"?><!DOCTYPE r [<!ENTITY a \"aaaaaaaaaa\"><!ENTITY b \
                  \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\">]><report-database>&b;</report-database>";
    assert!(matches!(
        refused(laughs, base),
        ResultsError::Invalid { .. }
    ));
    let cases = [
        ("<other/>", "root element"),
        (
            "<report-database><items><item><values/></item></items></report-database>",
            "category",
        ),
        ("not xml at all", "XML"),
        (
            "<report-database><items><item><category>a</category><values>\n<value>box: (0.0005,0;1,1)</value></values></item></items></report-database>",
            "grid",
        ),
        (
            "<report-database><items><item><category>a</category><values><value>box: (x,0;1,1)</value></values></item></items></report-database>",
            "not a number",
        ),
        (
            "<report-database><items><item><category>a</category><values><value>box: (1e300,0;1,1)</value></values></item></items></report-database>",
            "coordinate range",
        ),
        (
            "<report-database><items><item><category>a</category><values><value>polygon: (0,0;1,1)</value></values></item></items></report-database>",
            "three points",
        ),
        (
            "<report-database><items><item><category>a</category><values><value>box: (0,0;1,1</value></values></item></items></report-database>",
            "not closed",
        ),
        (
            "<report-database><items><item><category>'a</category><values/></item></items></report-database>",
            "not closed",
        ),
    ];
    for (text, says) in cases {
        let e = refused(text, base);
        assert!(e.to_string().contains(says), "{text}: {e}");
        assert!(matches!(e, ResultsError::Invalid { .. }), "{text}: {e:?}");
    }
    // The grid error names the line the value is on.
    let e = refused(cases[3].0, base).to_string();
    assert!(e.starts_with("line 2:"), "{e}");
}

#[test]
fn a_damaged_file_never_panics() {
    // Every kind of damage a file can take, applied at random places in the hand-written one:
    // a byte changed, a run cut out, a run repeated. Each must read or be refused, never panic,
    // and a read must hold no more items than the damaged file has.
    let mut rng = Lcg(42);
    let bytes = DATABASE.as_bytes();
    for round in 0..3000 {
        let mut b = bytes.to_vec();
        for _ in 0..1 + rng.below(4) {
            let at = rng.below(b.len() as u64) as usize;
            match rng.below(3) {
                0 => b[at] = b"<>/;:,.()'\"&0123456789-e "[rng.below(25) as usize],
                1 => {
                    let end = (at + rng.below(40) as usize).min(b.len());
                    b.drain(at..end);
                }
                _ => {
                    let end = (at + rng.below(40) as usize).min(b.len());
                    let run = b[at..end].to_vec();
                    b.splice(at..at, run);
                }
            }
            if b.is_empty() {
                break;
            }
        }
        let Ok(text) = String::from_utf8(b) else {
            continue;
        };
        if let Ok(run) = parse(&text, &options()) {
            assert!(
                run.findings.len() <= text.matches("<item").count(),
                "round {round}"
            );
        }
    }
}

#[test]
fn a_finding_in_the_top_cell_needs_the_top_named_to_be_written() {
    let run = Results {
        findings: vec![Finding::new("r", vec![rect(0, 0, 1, 1)])],
        ..Results::default()
    };
    assert!(matches!(
        write(&run, &WriteOptions { um_per_dbu: UM }),
        Err(ResultsError::Unwritable(_))
    ));
}

/// A review of a hundred thousand lines, every finding reviewed twice, reads in seconds: a line
/// finds the one before it of the same finding by its key, not by a walk over every review read
/// so far, which took a minute for eight thousand lines.
#[test]
fn a_hundred_thousand_review_lines_read_in_seconds() {
    const N: i64 = 50_000;
    let review = |i: i64, flag| Review {
        finding: Finding::new("r", vec![rect(i * 20, 0, i * 20 + 10, 10)]),
        flag,
        note: None,
        decider: None,
        date: None,
    };
    let mut lines: Vec<Review> = (0..N).map(|i| review(i, Flag::Visited)).collect();
    lines.extend((0..N).map(|i| review(i, Flag::Important)));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    std::fs::write(&file, review_lines(&lines)).unwrap();
    let started = std::time::Instant::now();
    let read = read_reviews(&file).unwrap();
    let took = started.elapsed();
    assert_eq!(read.len(), N as usize);
    assert!(read.iter().all(|r| r.flag == Flag::Important));
    // Some seconds in a debug build on a busy machine; the walk it replaces took hours here.
    assert!(took.as_secs() < 60, "{took:?}");
}

/// A finding waived and then marked again is not waived: the waivers of a review are the waived
/// findings of the review as it stands, the later line of a finding winning, as `read_reviews`
/// reads it. And a waived line whose key disagrees with its finding is refused here as it is
/// there, rather than waiving a geometry nobody can say was meant.
#[test]
fn a_finding_waived_and_then_marked_again_is_not_waived() {
    let f = Finding::new("r", vec![rect(0, 0, 10, 10)]);
    let other = Finding::new("r", vec![rect(20, 0, 30, 10)]);
    let review = |f: &Finding, flag| Review {
        finding: f.clone(),
        flag,
        note: Some("why".into()),
        decider: None,
        date: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    let lines = review_lines(&[
        review(&f, Flag::Waived),
        review(&other, Flag::Visited),
        review(&f, Flag::Visited),
        review(&other, Flag::Waived),
    ]);
    std::fs::write(&file, &lines).unwrap();
    let mut waivers = read_waivers(&file).unwrap();
    assert_eq!(waivers.len(), 1, "the un-waived finding no longer waives");
    assert_eq!(waivers.covering(&f).unwrap(), None);
    assert_eq!(waivers.covering(&other).unwrap(), Some(0));

    let edited = review_lines(&[review(&f, Flag::Waived)]).replacen("[10,10]", "[10,11]", 1);
    std::fs::write(&file, edited).unwrap();
    let e = read_waivers(&file).unwrap_err().to_string();
    assert!(e.contains(":1:") && e.contains("key"), "{e}");
}

/// A waived review line waives its own finding and no other: the same rule name and geometry
/// under another category, or in another cell's frame, is another finding and stays a violation.
/// A findings line that names a cell, given a reason, is held to its cell in the same way.
#[test]
fn a_waived_line_waives_only_its_own_category_and_cell() {
    let mut own = Finding::new("m1", vec![rect(0, 0, 10, 10)]);
    own.category = path(&["metal1"]);
    own.cell = Some("INV".into());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    let waived = Review {
        finding: own.clone(),
        flag: Flag::Waived,
        note: None,
        decider: None,
        date: None,
    };
    std::fs::write(&file, review_lines(&[waived])).unwrap();
    let mut waivers = read_waivers(&file).unwrap();
    assert_eq!(waivers.covering(&own).unwrap(), Some(0));
    let mut top = own.clone();
    top.cell = None;
    assert_eq!(waivers.covering(&top).unwrap(), None, "another cell");
    let mut elsewhere = own.clone();
    elsewhere.category = path(&["metal9"]);
    assert_eq!(
        waivers.covering(&elsewhere).unwrap(),
        None,
        "another category"
    );
    let mut bare = own.clone();
    bare.category.clear();
    bare.cell = None;
    assert_eq!(waivers.covering(&bare).unwrap(), None, "neither");

    // A plain waiver line naming a cell, and an empty cell name read as the top.
    let file = dir.path().join("w.jsonl");
    std::fs::write(
        &file,
        "{\"rule\":\"m1\",\"cell\":\"INV\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]],\"reason\":\"x\"}\n\
         {\"rule\":\"m2\",\"cell\":\"\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]],\"reason\":\"y\"}\n\
         {\"rule\":\"m3\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]],\"reason\":\"z\"}\n",
    )
    .unwrap();
    let mut waivers = read_waivers(&file).unwrap();
    let at = |rule: &str, cell: Option<&str>| {
        let mut f = Finding::new(rule, vec![rect(0, 0, 10, 10)]);
        f.cell = cell.map(str::to_string);
        f
    };
    assert_eq!(waivers.covering(&at("m1", Some("INV"))).unwrap(), Some(0));
    assert_eq!(waivers.covering(&at("m1", None)).unwrap(), None);
    assert_eq!(waivers.covering(&at("m2", None)).unwrap(), Some(1));
    assert_eq!(waivers.covering(&at("m2", Some(""))).unwrap(), Some(1));
    // A line naming neither waives its rule wherever it is, as waivers always have.
    assert_eq!(waivers.covering(&at("m3", Some("INV"))).unwrap(), Some(2));
}

/// A last line cut off as it was written is passed over and counted, and the rest of the review
/// still reads; a new line is added after the lines that read, the cut one dropped, so the file
/// reads again afterwards. A bad line anywhere else is refused, and nothing is added after it.
#[test]
fn a_cut_off_last_line_is_passed_over_and_a_bad_one_elsewhere_is_refused() {
    let f = Finding::new("r", vec![rect(0, 0, 10, 10)]);
    let g = Finding::new("r", vec![rect(20, 0, 30, 10)]);
    let review = |f: &Finding, flag| Review {
        finding: f.clone(),
        flag,
        note: None,
        decider: None,
        date: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    let whole = review_lines(&[review(&f, Flag::Waived)]);
    let cut = format!("{whole}{{\"key\":\"ab");
    std::fs::write(&file, &cut).unwrap();
    let read = read_review_file(&file).unwrap();
    assert_eq!(read.reviews, vec![review(&f, Flag::Waived)]);
    assert_eq!(read.cut_off, 1);
    assert_eq!(read_reviews(&file).unwrap().len(), 1);
    assert_eq!(read_waivers(&file).unwrap().len(), 1);

    append_review(&file, &review(&g, Flag::Important)).unwrap();
    let read = read_review_file(&file).unwrap();
    assert_eq!(read.cut_off, 0, "the cut line is gone");
    assert_eq!(
        read.reviews,
        vec![review(&f, Flag::Waived), review(&g, Flag::Important)]
    );

    // The same cut line in the middle is refused, and an append leaves the file as it was.
    let middle = format!("{{\"key\":\"ab\n{whole}");
    std::fs::write(&file, &middle).unwrap();
    let e = read_reviews(&file).unwrap_err().to_string();
    assert!(e.contains(":1:"), "{e}");
    assert!(append_review(&file, &review(&g, Flag::Visited)).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), middle);
    // A last line with a newline after it was finished, so it is a bad line, not a cut one.
    std::fs::write(&file, format!("{whole}{{\"key\":\"ab\n")).unwrap();
    assert!(read_reviews(&file).is_err());
    // And a waiver file written by hand is held to its last line.
    let waivers = dir.path().join("w.jsonl");
    std::fs::write(
        &waivers,
        "{\"piece\":[[[0,0],[1,0],[1,1],[0,1]]]}\n{\"piece\":",
    )
    .unwrap();
    assert!(read_waivers(&waivers).is_err());
}

/// The depth limit holds for an item's own category path, which makes a branch of the tree when
/// it is not declared, as for the tree the database declares.
#[test]
fn an_item_path_deeper_than_the_limit_is_refused() {
    let item = |depth: usize| {
        format!(
            "<report-database><items><item><category>{}</category><values><value>box: (0,0;1,1)\
             </value></values></item></items></report-database>",
            vec!["x"; depth].join(".")
        )
    };
    let limits = ReadLimits {
        depth: 64,
        ..ReadLimits::default()
    };
    assert_eq!(
        refused(&item(65), limits).limit().map(|l| l.name),
        Some("category_depth")
    );
    assert_eq!(
        refused(&item(3000), limits).limit().map(|l| l.name),
        Some("category_depth")
    );
    let run = parse(&item(64), &options()).unwrap();
    assert_eq!(run.findings[0].category.len(), 63);
}

/// A box with a side of no width is given one database unit there, as an edge is, so it has an
/// area and an imported run of it compares with itself as unchanged rather than fixed and new.
#[test]
fn a_box_of_no_width_is_given_one_unit() {
    let text = "<report-database><items>\
        <item><category>a</category><values><value>box: (0,0;0,1)</value></values></item>\
        <item><category>a</category><values><value>box: (5,5;5,5)</value></values></item>\
        </items></report-database>";
    let run = parse(text, &options()).unwrap();
    assert_eq!(run.findings[0].piece, vec![rect(0, 0, 1, 1000)]);
    assert_eq!(run.findings[1].piece, vec![rect(5000, 5000, 5001, 5001)]);
    let groups = compare(&run.findings, &run.findings, 0).unwrap();
    assert_eq!(groups.len(), 2);
    assert!(groups.iter().all(|g| g.change == Change::Unchanged));
}

/// A polygon with an edge at an angle is the box its points span, and counted: every use of a
/// finding reads its piece as rectilinear, so the run compares with itself as unchanged, a waived
/// item of it waives, and the box holds the whole of the violation.
#[test]
fn a_polygon_at_an_angle_is_held_as_its_box_and_counted() {
    let text = "<report-database><top-cell>TOP</top-cell><items>\
        <item><tags>waived</tags><category>a.b</category><cell>TOP</cell><values>\
        <value>polygon: (0,0;1,0;1.5,1;0,1)</value></values></item>\
        <item><category>a.b</category><cell>TOP</cell><values>\
        <value>polygon: (5,5;6,6;5,7)</value><value>box: (5,5;5.5,5.5)</value></values></item>\
        <item><category>a.b</category><cell>TOP</cell><values>\
        <value>polygon: (10,10;11,10;11,11;10,11)</value></values></item>\
        </items></report-database>";
    let run = parse(text, &options()).unwrap();
    assert_eq!(run.boxed, 2, "the two items with a polygon at an angle");
    assert_eq!(run.findings[0].piece, vec![rect(0, 0, 1500, 1000)]);
    // With a second value, the union of the two: the box takes the small one in.
    assert_eq!(run.findings[1].area().unwrap(), 1000 * 2000);
    assert_eq!(
        run.findings[1].bbox(),
        Some(rectilis_geom::Rect::from_points(
            Point::new(5000, 5000),
            Point::new(6000, 7000)
        ))
    );
    assert_eq!(
        run.findings[2].piece,
        vec![rect(10_000, 10_000, 11_000, 11_000)]
    );
    let groups = compare(&run.findings, &run.findings, 0).unwrap();
    assert_eq!(groups.len(), 3);
    assert!(groups.iter().all(|g| g.change == Change::Unchanged));

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    std::fs::write(&file, review_lines(&run.reviews)).unwrap();
    let mut waivers = read_waivers(&file).unwrap();
    assert_eq!(waivers.covering(&run.findings[0]).unwrap(), Some(0));
    // And a written run reads back as itself.
    let written = write(&run, &WriteOptions { um_per_dbu: UM }).unwrap();
    let again = parse(&written, &options()).unwrap();
    assert_eq!(again.findings, run.findings);
    assert_eq!(again.boxed, 0);
}

/// What the format does not allow is refused rather than read some other way: a root element in a
/// namespace, which is another format's; a second bracketed list in a box or a polygon, which
/// would be dropped; and a coordinate that is not a whole number of database units, however near
/// one, with no tolerance. A comment inside a value is passed over, not taken as its end.
#[test]
fn what_the_format_does_not_allow_is_refused_and_a_comment_is_passed_over() {
    let item = |value: &str| {
        format!(
            "<report-database><items><item><category>a</category><values><value>{value}</value>\
             </values></item></items></report-database>"
        )
    };
    let base = ReadLimits::default();
    for (text, says) in [
        (
            "<report-database xmlns=\"urn:other\"><items/></report-database>".to_string(),
            "namespace",
        ),
        (
            "<r:report-database xmlns:r=\"urn:other\"/>".to_string(),
            "namespace",
        ),
        (
            item("polygon: (0,0;1,0;1,1;0,1) (5,5;6,5;6,6)"),
            "one bracketed point list",
        ),
        (item("box: (0,0;1,1) (2,2;3,3)"), "one bracketed point list"),
        (item("box: (0.0010004,0;1,1)"), "grid"),
        (item("box: (0.0009999999,0;1,1)"), "grid"),
        (item("box: (1e-4,0;1,1)"), "grid"),
    ] {
        let e = refused(&text, base);
        assert!(e.to_string().contains(says), "{text}: {e}");
    }
    let run = parse(&item("box: (0,0;<!-- a note -->1,1)"), &options()).unwrap();
    assert_eq!(run.findings[0].piece, vec![rect(0, 0, 1000, 1000)]);
    let run = parse(&item("box: (0,0;<![CDATA[1,]]>1)"), &options()).unwrap();
    assert_eq!(run.findings[0].piece, vec![rect(0, 0, 1000, 1000)]);
    // Exact where a float division is not: 0.123 um is 123 units, and so is 1.23e-1 and 123e-3.
    for v in ["0.123", "1.23e-1", "123e-3", "0.12300", "+0.123"] {
        let run = parse(&item(&format!("box: (0,0;{v},1)")), &options()).unwrap();
        assert_eq!(run.findings[0].piece, vec![rect(0, 0, 123, 1000)], "{v}");
    }
    // At a unit that is not a power of ten, read exactly too.
    let run = parse(
        &item("box: (0.00075,-0.0005;1.00025,1)"),
        &ReadOptions {
            um_per_dbu: 0.00025,
            limits: base,
        },
    )
    .unwrap();
    assert_eq!(run.findings[0].piece, vec![rect(3, -2, 4001, 4000)]);
}

/// The key does not change with a vertex that repeats the one before it or lies on the straight
/// run between its neighbours, which say nothing of the piece; the count of category groups is
/// hashed, so a group named like a field cannot make two findings one; and no cell and a cell of
/// no name are the top alike, here and in `compare`.
#[test]
fn the_review_key_drops_what_says_nothing_and_counts_the_groups() {
    let one = Finding::new("r", vec![rect(0, 0, 10, 10)]);
    let mut repeated = one.clone();
    repeated.piece[0].points.insert(1, Point::new(0, 0));
    repeated.piece[0].points.push(Point::new(0, 10));
    let mut collinear = one.clone();
    collinear.piece[0].points.insert(1, Point::new(5, 0));
    collinear.piece[0].points.insert(3, Point::new(10, 7));
    let mut spike = one.clone();
    // Out along the bottom edge and back again.
    spike.piece[0]
        .points
        .splice(1..1, [Point::new(15, 0), Point::new(10, 0)]);
    for (what, f) in [
        ("repeated", &repeated),
        ("collinear", &collinear),
        ("spike", &spike),
    ] {
        assert_eq!(review_key(&one), review_key(f), "{what}");
    }

    // Without the count, these two hash the same bytes: a group named `rule` stands where the
    // field's name would, and an empty ring where the empty cell name would.
    let mut a = Finding::new("rule", vec![Polygon { points: vec![] }, rect(0, 0, 1, 1)]);
    a.cell = Some("cell".into());
    let mut b = Finding::new("cell", vec![rect(0, 0, 1, 1)]);
    b.category = path(&["rule"]);
    assert_ne!(review_key(&a), review_key(&b));

    let mut empty = one.clone();
    empty.cell = Some(String::new());
    assert_eq!(review_key(&one), review_key(&empty));
    let groups = compare(std::slice::from_ref(&one), &[empty], 0).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].change, Change::Unchanged);
    assert_eq!(groups[0].cell, None);
}

/// The same rule in two cells is two rules: coordinates in two cells' frames are not one place
/// however they overlap, so a finding gone from one cell is fixed there while the other cell's
/// stays unchanged. Compared by rule alone, the two would be one place, unchanged.
#[test]
fn the_same_rule_in_two_cells_is_compared_cell_by_cell() {
    let at = |cell: &str| {
        let mut f = Finding::new("m1.1", vec![rect(0, 0, 10, 10)]);
        f.category = path(&["metal1"]);
        f.cell = Some(cell.to_string());
        f
    };
    let before = vec![at("INV"), at("NAND")];
    let after = vec![at("NAND")];
    let groups = compare(&before, &after, 0).unwrap();
    let mut seen: Vec<(Option<String>, Change)> =
        groups.iter().map(|g| (g.cell.clone(), g.change)).collect();
    seen.sort_by_key(|(c, _)| c.clone());
    assert_eq!(
        seen,
        vec![
            (Some("INV".to_string()), Change::Fixed),
            (Some("NAND".to_string()), Change::Unchanged),
        ]
    );
    // And the top is a cell of its own.
    let mut top = at("INV");
    top.cell = None;
    let groups = compare(&[top], &before[..1], 0).unwrap();
    let changes: Vec<Change> = groups.iter().map(|g| g.change).collect();
    assert_eq!(changes.len(), 2);
    assert!(changes.contains(&Change::Fixed) && changes.contains(&Change::New));
}

/// A run of a hundred thousand rules under ten thousand categories: its tree, its database read
/// with every category declared, and the database written, each in seconds. Each walked every
/// branch for every branch before, which at this size is hours.
#[test]
fn a_hundred_thousand_categories_are_read_and_written_in_seconds() {
    const N: usize = 100_000;
    let findings: Vec<Finding> = (0..N)
        .map(|i| {
            let mut f = Finding::new(format!("r{i}"), vec![rect(0, 0, 1, 1)]);
            f.category = vec![format!("g{}", i / 10)];
            f.cell = Some(format!("c{}", i % 1000));
            f
        })
        .collect();
    let started = std::time::Instant::now();
    let branches = rectilis_index::findings::tree(&findings);
    assert_eq!(branches.len(), N + N / 10);
    assert_eq!(branches[0].path, path(&["g0"]));
    assert_eq!(branches[1].path, path(&["g0", "r0"]));
    assert_eq!(branches[11].path, path(&["g1"]));
    let run = Results {
        top: Some("TOP".into()),
        findings: findings.clone(),
        ..Results::default()
    };
    let text = write(&run, &WriteOptions { um_per_dbu: UM }).unwrap();
    let back = parse(&text, &options()).unwrap();
    assert_eq!(back.categories.len(), N + N / 10);
    assert_eq!(back.findings, findings);
    let took = started.elapsed();
    // Some seconds in a debug build on a busy machine.
    assert!(took.as_secs() < 120, "{took:?}");
}

/// A visited mark is added only for a finding the review does not hold, as the file is when the
/// mark is made, and the review that stands is given back: a flag another reader set since is
/// never taken over by a mark nobody chose. Nothing is added to a file of another kind.
#[test]
fn a_visited_mark_is_added_only_where_nothing_is_decided() {
    let f = Finding::new("r", vec![rect(0, 0, 10, 10)]);
    let g = Finding::new("r", vec![rect(20, 0, 30, 10)]);
    let review = |f: &Finding, flag| Review {
        finding: f.clone(),
        flag,
        note: None,
        decider: None,
        date: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    std::fs::write(&file, review_lines(&[review(&f, Flag::Waived)])).unwrap();
    let standing = append_unreviewed(
        &file,
        &[review(&f, Flag::Visited), review(&g, Flag::Visited)],
    )
    .unwrap();
    assert_eq!(
        standing,
        vec![review(&f, Flag::Waived), review(&g, Flag::Visited)]
    );
    assert_eq!(
        read_reviews(&file).unwrap(),
        vec![review(&f, Flag::Waived), review(&g, Flag::Visited)]
    );
    // Once more adds nothing.
    let before = std::fs::read_to_string(&file).unwrap();
    append_unreviewed(&file, &[review(&g, Flag::Visited)]).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    let findings = dir.path().join("x.review.jsonl");
    let text = "{\"rule\":\"r\",\"piece\":[[[0,0],[1,0],[1,1],[0,1]]]}\n";
    std::fs::write(&findings, text).unwrap();
    assert!(append_unreviewed(&findings, &[review(&g, Flag::Visited)]).is_err());
    assert!(append_review(&findings, &review(&g, Flag::Waived)).is_err());
    assert_eq!(std::fs::read_to_string(&findings).unwrap(), text);
}

/// A review written by hand may leave out every `key`, as a review is read, and is added to as
/// one the viewer wrote is. A first line with no `flag` is a waiver, which is a findings line with
/// a reason, so that file is findings and not a review, and nothing is added to it.
#[test]
fn a_review_written_by_hand_without_keys_is_added_to() {
    let f = Finding::new("r", vec![rect(0, 0, 10, 10)]);
    let g = Finding::new("r", vec![rect(20, 0, 30, 10)]);
    let review = |f: &Finding, flag| Review {
        finding: f.clone(),
        flag,
        note: None,
        decider: None,
        date: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    let by_hand =
        "{\"flag\":\"waived\",\"rule\":\"r\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]]}\n";
    std::fs::write(&file, by_hand).unwrap();
    append_review(&file, &review(&g, Flag::Important)).unwrap();
    assert_eq!(
        read_reviews(&file).unwrap(),
        vec![review(&f, Flag::Waived), review(&g, Flag::Important)]
    );
    let standing = append_unreviewed(&file, &[review(&f, Flag::Visited)]).unwrap();
    assert_eq!(standing, vec![review(&f, Flag::Waived)]);

    let waivers = dir.path().join("w.review.jsonl");
    let text = "{\"rule\":\"r\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]],\"reason\":\"ok\"}\n";
    std::fs::write(&waivers, text).unwrap();
    let e = append_review(&waivers, &review(&g, Flag::Waived)).unwrap_err();
    assert!(e.to_string().contains("is findings"), "{e}");
    assert_eq!(std::fs::read_to_string(&waivers).unwrap(), text);
}

/// A log of the review file reads it once while only it adds to the file, and again as soon as
/// another writer has: a mark never takes the place of what that writer decided.
#[test]
fn a_review_log_reads_the_file_again_only_when_another_writer_changed_it() {
    let review = |x: i64, flag| Review {
        finding: Finding::new("r", vec![rect(x, 0, x + 10, 10)]),
        flag,
        note: None,
        decider: None,
        date: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("r.review.jsonl");
    let first: Vec<Review> = (0..1000).map(|i| review(i * 20, Flag::Visited)).collect();
    std::fs::write(&file, review_lines(&first)).unwrap();

    let mut log = ReviewLog::new(&file);
    for i in 1000..1200 {
        log.mark_unreviewed(&[review(i * 20, Flag::Visited)])
            .unwrap();
    }
    log.append(&[review(0, Flag::Important)]).unwrap();
    assert_eq!(log.reads(), 1, "read once, however many marks");
    assert_eq!(read_reviews(&file).unwrap().len(), 1200);
    assert_eq!(
        log.get(&review(0, Flag::Visited).key()).map(|r| r.flag),
        Some(Flag::Important)
    );

    // Another reader waives a finding this log has not marked yet.
    append_review(&file, &review(1200 * 20, Flag::Waived)).unwrap();
    let standing = log
        .mark_unreviewed(&[review(1200 * 20, Flag::Visited)])
        .unwrap();
    assert_eq!(
        standing[0].flag,
        Flag::Waived,
        "the other reader's flag stands"
    );
    assert_eq!(log.reads(), 2);
    assert_eq!(read_reviews(&file).unwrap().len(), 1201, "no mark added");

    // A file put in its place, as an import writes one, is another file however long it is.
    let other = dir.path().join("other");
    std::fs::write(&other, review_lines(&[review(5000, Flag::Waived)])).unwrap();
    std::fs::rename(&other, &file).unwrap();
    let standing = log.mark_unreviewed(&[review(5000, Flag::Visited)]).unwrap();
    assert_eq!(standing[0].flag, Flag::Waived);
    assert_eq!(log.reads(), 3);
}
