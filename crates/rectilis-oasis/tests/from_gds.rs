// SPDX-License-Identifier: MIT OR Apache-2.0
//! GDSII structures converted to OASIS cells: the flattened result must match the flattened
//! source, exactly or within the approximation rule of the plan's global constraints.

use rectilis_fixtures::{Exactness, cases, random_library, random_top};
use rectilis_gds::{
    Aref, Boundary, Element as GdsElement, FlatLayout, FlattenOptions, GdsBox, Library, Node, Path,
    PathType, Sref, Strans, Structure, flatten,
};
use rectilis_geom::{Point, Polygon};
use rectilis_oasis::{
    ConvertOptions, Element, OasisError, OasisLibrary, OasisStreamWriter, ReadOptions, Repetition,
    StreamWriteOptions, aref_repetition, cell_from_gds, element_from_gds, parse_oasis,
    to_gds_library,
};

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

/// A polygon in a form independent of its start vertex, winding and a repeated closing vertex.
fn canonical(points: &[Point]) -> Vec<(i64, i64)> {
    let mut v: Vec<(i64, i64)> = points.iter().map(|p| (p.x, p.y)).collect();
    if v.len() > 1 && v.first() == v.last() {
        v.pop();
    }
    let area2: i128 = (0..v.len())
        .map(|i| {
            let (a, b) = (v[i], v[(i + 1) % v.len()]);
            i128::from(a.0) * i128::from(b.1) - i128::from(b.0) * i128::from(a.1)
        })
        .sum();
    if area2 < 0 {
        v.reverse();
    }
    if let Some(start) = (0..v.len()).min_by_key(|&i| v[i]) {
        v.rotate_left(start);
    }
    v
}

fn sorted_polygons(polys: &[Polygon]) -> Vec<Vec<(i64, i64)>> {
    let mut v: Vec<_> = polys.iter().map(|q| canonical(&q.points)).collect();
    v.sort();
    v
}

fn sorted_texts(f: &FlatLayout) -> Vec<(u16, u16, String, i64, i64)> {
    let mut t: Vec<_> = f
        .texts
        .iter()
        .map(|t| {
            (
                t.layer,
                t.texttype,
                t.string.clone(),
                t.origin.x,
                t.origin.y,
            )
        })
        .collect();
    t.sort();
    t
}

/// `None` when the layouts agree under `exactness`, else the first difference.
fn difference(a: &FlatLayout, b: &FlatLayout, exactness: Exactness) -> Option<String> {
    if sorted_texts(a) != sorted_texts(b) {
        return Some("texts differ".into());
    }
    if a.shapes.keys().ne(b.shapes.keys()) {
        return Some(format!(
            "layers differ: {:?} vs {:?}",
            a.shapes.keys().collect::<Vec<_>>(),
            b.shapes.keys().collect::<Vec<_>>()
        ));
    }
    for (key, pa) in &a.shapes {
        let pb = &b.shapes[key];
        match exactness {
            Exactness::Exact => {
                if sorted_polygons(pa) != sorted_polygons(pb) {
                    return Some(format!("polygons differ on layer {key:?}"));
                }
            }
            Exactness::Approx => {
                let area = |v: &[Polygon]| v.iter().map(|q| q.area2()).sum::<i128>().abs();
                let perim = |v: &[Polygon]| v.iter().map(|q| q.perimeter2()).sum::<u128>();
                let slack = 2 * (perim(pa) + perim(pb)) as i128;
                if (area(pa) - area(pb)).abs() > slack {
                    return Some(format!("area differs on layer {key:?}"));
                }
                let bbox = |v: &[Polygon]| {
                    rectilis_geom::Rect::bounding(v.iter().flat_map(|q| q.points.iter().copied()))
                };
                match (bbox(pa), bbox(pb)) {
                    (Some(x), Some(y)) => {
                        let close = |m: i64, n: i64| (m - n).abs() <= 2;
                        if !(close(x.min.x, y.min.x)
                            && close(x.min.y, y.min.y)
                            && close(x.max.x, y.max.x)
                            && close(x.max.y, y.max.y))
                        {
                            return Some(format!("bbox differs on layer {key:?}"));
                        }
                    }
                    (None, None) => {}
                    _ => return Some(format!("one side empty on layer {key:?}")),
                }
            }
        }
    }
    None
}

fn through_oasis(lib: &Library, round_segments: u32) -> Library {
    let cells = lib
        .structures
        .iter()
        .map(|s| cell_from_gds(s, round_segments).unwrap())
        .collect();
    let oasis = OasisLibrary {
        version: "1.0".into(),
        unit: 1.0 / lib.user_units_per_dbu,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    to_gds_library(&oasis, &ConvertOptions::default()).unwrap()
}

fn check(name: &str, lib: &Library, top: &str, exactness: Exactness) {
    let opts = FlattenOptions::default();
    let want = flatten(lib, top, &opts).unwrap();
    let back = through_oasis(lib, opts.round_segments);
    let got = flatten(&back, top, &opts).unwrap();
    if let Some(d) = difference(&want, &got, exactness) {
        panic!("{name}: {d}");
    }
}

#[test]
fn every_gds_case_round_trips() {
    for case in cases() {
        if matches!(case.name, "strans_abs_flags" | "duplicate_structure_names") {
            continue;
        }
        check(case.name, &case.library, &case.top, case.exactness);
    }
    for seed in 0..20 {
        let lib = random_library(seed);
        let top = random_top(&lib);
        check(&format!("random {seed}"), &lib, &top, Exactness::Exact);
    }
}

fn case_structure(name: &str, structure: &str) -> Structure {
    cases()
        .into_iter()
        .find(|c| c.name == name)
        .unwrap()
        .library
        .structures
        .into_iter()
        .find(|s| s.name == structure)
        .unwrap()
}

fn replicated(cell: &rectilis_oasis::Cell) -> Vec<Repetition> {
    cell.elements
        .iter()
        .filter_map(|e| match e {
            Element::Placement(p) => p.repetition.clone(),
            _ => None,
        })
        .collect()
}

#[test]
fn aref_with_integral_spacing_is_grid() {
    let top = case_structure("aref_grid", "TOP");
    let cell = cell_from_gds(&top, 64).unwrap();
    let reps = replicated(&cell);
    assert_eq!(reps.len(), 5);
    assert!(
        reps.iter().all(|r| matches!(r, Repetition::Grid { .. })),
        "{reps:?}"
    );
    assert_eq!(
        reps[0],
        Repetition::Grid {
            cols: 4,
            rows: 3,
            col_step: p(40, 0),
            row_step: p(0, 40),
        }
    );
    assert_eq!(
        reps[1],
        Repetition::Grid {
            cols: 4,
            rows: 3,
            col_step: p(0, 40),
            row_step: p(-40, 0),
        }
    );
}

#[test]
fn aref_with_non_integral_spacing_is_explicit() {
    let top = case_structure("aref_skewed", "TOP");
    let cell = cell_from_gds(&top, 64).unwrap();
    let reps = replicated(&cell);
    assert_eq!(reps.len(), 2);
    // Despite the case name the spacing here is integral: (3, 3) with column step (30, 10) and
    // row step (-10, 30) is a skewed lattice that a grid (type 8) carries.
    assert!(matches!(
        reps[0],
        Repetition::Grid {
            cols: 3,
            rows: 3,
            ..
        }
    ));
    // (4, 2) and a rotated unit: 140 / 4 = 35 and 70 / 2 = 35, also integral.
    assert!(matches!(
        reps[1],
        Repetition::Grid {
            cols: 4,
            rows: 2,
            ..
        }
    ));

    // A spacing that does not divide: the far corner is 10 away over 3 columns.
    let a = Aref {
        sname: "UNIT".into(),
        strans: Strans::default(),
        cols: 3,
        rows: 2,
        origin: p(0, 0),
        col_point: p(10, 0),
        row_point: p(0, 7),
        properties: vec![],
    };
    let rep = aref_repetition(&a).unwrap();
    let Repetition::Explicit { offsets } = rep else {
        panic!("expected explicit, got {rep:?}");
    };
    assert_eq!(offsets.len(), 6);
    assert_eq!(offsets[0], p(0, 0));
    // Instance (c, r) is at c * 10/3 + r * (0, 3.5), rounded half away from zero.
    let want: Vec<Point> = (0..3)
        .flat_map(|c| (0..2).map(move |r| (c, r)))
        .map(|(c, r)| {
            let step = 10.0 / 3.0;
            let x = (f64::from(c) * step).round() as i64;
            let y = (f64::from(r) * 3.5).round() as i64;
            p(x, y)
        })
        .collect();
    assert_eq!(offsets, want);
}

#[test]
fn aref_with_non_integral_spacing_flattens_like_the_source() {
    let unit = Structure {
        name: "UNIT".into(),
        elements: vec![GdsElement::Boundary(Boundary {
            layer: 1,
            datatype: 0,
            points: vec![p(0, 0), p(2, 0), p(2, 2), p(0, 2)],
            properties: vec![],
        })],
    };
    let top = Structure {
        name: "TOP".into(),
        elements: vec![GdsElement::Aref(Aref {
            sname: "UNIT".into(),
            strans: Strans::default(),
            cols: 3,
            rows: 2,
            origin: p(0, 0),
            col_point: p(10, 0),
            row_point: p(0, 7),
            properties: vec![],
        })],
    };
    let lib = Library {
        name: "L".into(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![unit, top],
    };
    check("skew", &lib, "TOP", Exactness::Exact);
}

#[test]
fn huge_aref_with_non_integral_spacing_is_refused() {
    let a = Aref {
        sname: "UNIT".into(),
        strans: Strans::default(),
        cols: 2000,
        rows: 2000,
        origin: p(0, 0),
        col_point: p(1, 0),
        row_point: p(0, 1),
        properties: vec![],
    };
    match aref_repetition(&a) {
        Err(OasisError::InvalidValue { what, .. }) => {
            assert_eq!(
                what,
                "AREF with non-integral spacing and more than 2^20 instances"
            )
        }
        other => panic!("{other:?}"),
    }
    // The same count with integral spacing stays a grid.
    let b = Aref {
        col_point: p(2000, 0),
        row_point: p(0, 2000),
        ..a
    };
    assert!(matches!(
        aref_repetition(&b).unwrap(),
        Repetition::Grid {
            cols: 2000,
            rows: 2000,
            ..
        }
    ));
}

fn path(width: i32, pathtype: PathType, ext: (i32, i32)) -> GdsElement {
    GdsElement::Path(Path {
        layer: 3,
        datatype: 1,
        pathtype,
        width,
        bgn_extn: ext.0,
        end_extn: ext.1,
        points: vec![p(0, 0), p(100, 0), p(100, 50)],
        properties: vec![],
    })
}

#[test]
fn paths_keep_their_form_unless_the_format_cannot() {
    let flush = element_from_gds(&path(10, PathType::Flush, (0, 0)), 64).unwrap();
    let Some(Element::Path(pa)) = flush else {
        panic!("{flush:?}")
    };
    assert_eq!(
        (pa.half_width, pa.start_extension, pa.end_extension),
        (5, 0, 0)
    );
    assert_eq!((pa.layer, pa.datatype), (3, 1));

    let half = element_from_gds(&path(-10, PathType::HalfWidth, (0, 0)), 64).unwrap();
    let Some(Element::Path(pa)) = half else {
        panic!("{half:?}")
    };
    assert_eq!(
        (pa.half_width, pa.start_extension, pa.end_extension),
        (5, 5, 5)
    );

    let custom = element_from_gds(&path(10, PathType::Custom, (2, 3)), 64).unwrap();
    let Some(Element::Path(pa)) = custom else {
        panic!("{custom:?}")
    };
    assert_eq!((pa.start_extension, pa.end_extension), (2, 3));

    // An odd width has no integer half-width.
    let odd = element_from_gds(&path(11, PathType::Flush, (0, 0)), 64).unwrap();
    assert!(matches!(odd, Some(Element::Polygon(_))), "{odd:?}");
}

#[test]
fn round_path_becomes_polygon() {
    let e = element_from_gds(&path(10, PathType::Round, (0, 0)), 16).unwrap();
    let Some(Element::Polygon(poly)) = e else {
        panic!("{e:?}")
    };
    // Two round ends add vertices beyond the square outline.
    assert!(poly.points.len() > 8, "{}", poly.points.len());
    assert_eq!((poly.layer, poly.datatype), (3, 1));
}

#[test]
fn node_is_none() {
    let n = GdsElement::Node(Node {
        layer: 1,
        nodetype: 0,
        points: vec![p(0, 0), p(1, 1)],
        properties: vec![],
    });
    assert_eq!(element_from_gds(&n, 64).unwrap(), None);
}

#[test]
fn boundaries_and_boxes_become_rectangles_or_polygons() {
    let square = vec![p(0, 0), p(10, 0), p(10, 20), p(0, 20)];
    let b = element_from_gds(
        &GdsElement::Boundary(Boundary {
            layer: 2,
            datatype: 5,
            points: square.clone(),
            properties: vec![],
        }),
        64,
    )
    .unwrap();
    let Some(Element::Rectangle(r)) = b else {
        panic!("{b:?}")
    };
    assert_eq!(
        (r.layer, r.datatype, r.at, r.width, r.height),
        (2, 5, p(0, 0), 10, 20)
    );

    // A box uses its boxtype as the datatype, as the flattener does.
    let x = element_from_gds(
        &GdsElement::Box(GdsBox {
            layer: 2,
            boxtype: 7,
            points: square,
            properties: vec![],
        }),
        64,
    )
    .unwrap();
    let Some(Element::Rectangle(r)) = x else {
        panic!("{x:?}")
    };
    assert_eq!(r.datatype, 7);

    let tri = element_from_gds(
        &GdsElement::Boundary(Boundary {
            layer: 2,
            datatype: 0,
            points: vec![p(0, 0), p(10, 0), p(0, 10)],
            properties: vec![],
        }),
        64,
    )
    .unwrap();
    assert!(matches!(tri, Some(Element::Polygon(_))));

    // Fewer than three distinct points is skipped, as the flattener skips it.
    let line = element_from_gds(
        &GdsElement::Boundary(Boundary {
            layer: 2,
            datatype: 0,
            points: vec![p(0, 0), p(10, 0), p(0, 0)],
            properties: vec![],
        }),
        64,
    )
    .unwrap();
    assert_eq!(line, None);
}

#[test]
fn sref_ignores_absolute_flags() {
    let s = GdsElement::Sref(Sref {
        sname: "A".into(),
        strans: Strans {
            reflect_x: true,
            abs_mag: true,
            abs_angle: true,
            mag: 2.0,
            angle_deg: 90.0,
        },
        origin: p(7, 8),
        properties: vec![],
    });
    let Some(Element::Placement(pl)) = element_from_gds(&s, 64).unwrap() else {
        panic!()
    };
    assert!(pl.flip && pl.repetition.is_none());
    assert_eq!(
        (pl.magnification, pl.angle_deg, pl.at),
        (2.0, 90.0, p(7, 8))
    );
}

/// Converted cells written through the strict stream writer and read back flatten like the
/// source. A grid with a singleton dimension (the `aref_grid` 1 x N array) must survive, since
/// the grid forms cannot carry a dimension of 1.
#[test]
fn every_gds_case_survives_the_stream_writer() {
    for case in cases() {
        if matches!(case.name, "strans_abs_flags" | "duplicate_structure_names") {
            continue;
        }
        let lib = &case.library;
        let mut w = OasisStreamWriter::new(
            Vec::new(),
            "1.0",
            1.0 / lib.user_units_per_dbu,
            StreamWriteOptions::default(),
        )
        .unwrap();
        for s in &lib.structures {
            w.write_cell(&cell_from_gds(s, 64).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", case.name));
        }
        let bytes = w.finish().unwrap();
        let back = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
        let gds = to_gds_library(&back, &ConvertOptions::default()).unwrap();
        let opts = FlattenOptions::default();
        let want = flatten(lib, &case.top, &opts).unwrap();
        let got = flatten(&gds, &case.top, &opts).unwrap();
        if let Some(d) = difference(&want, &got, case.exactness) {
            panic!("{}: {d}", case.name);
        }
    }
}

/// `rewrite` carries a GDSII value as the bytes the file held: Latin-1 0xE9 stays one byte.
#[test]
fn a_gds_property_keeps_its_latin1_bytes() {
    let prop = rectilis_gds::Property {
        attr: 2,
        value: "caf\u{e9}".into(),
    };
    let el = GdsElement::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10)],
        properties: vec![prop],
    });
    let out = element_from_gds(&el, 64).unwrap().unwrap();
    assert_eq!(
        out.properties()[0].values,
        vec![
            rectilis_oasis::PropValue::UInt(2),
            rectilis_oasis::PropValue::BString(b"caf\xe9".to_vec()),
        ]
    );
}
