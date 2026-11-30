// SPDX-License-Identifier: MIT OR Apache-2.0
//! The C ABI, called the way C calls it: raw pointers, out parameters and callbacks.
//!
//! These run without a C compiler, so the boundary is held on every `cargo test`. The C and C++
//! programs in `tests/c` are a separate stage and prove the header is usable, not that the
//! behaviour is right - that is here.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::fs;
use std::path::Path;
use std::ptr;

use rectilis::{
    RECTILIS_CELL_ORDER_PLACEMENTS, RectilisBoolOp, RectilisCellFigures, RectilisChange,
    RectilisCheckSummary, RectilisDiffOptions, RectilisDiffSummary, RectilisError, RectilisIndex,
    RectilisInfo, RectilisLimit, RectilisPlace, RectilisPlaces, RectilisRect, RectilisRegion,
    RectilisRule, RectilisRuleKind, rectilis_boolean, rectilis_cell_bbox, rectilis_cell_by_name,
    rectilis_cell_info, rectilis_cell_layer_counts, rectilis_cell_layer_totals, rectilis_cell_name,
    rectilis_cell_rows, rectilis_cells, rectilis_check, rectilis_components_at,
    rectilis_components_count, rectilis_components_free, rectilis_diff, rectilis_error_code,
    rectilis_error_exit_code, rectilis_error_free, rectilis_error_limit, rectilis_error_message,
    rectilis_finding_area, rectilis_finding_bbox, rectilis_finding_perimeter,
    rectilis_finding_rings, rectilis_finding_rule, rectilis_findings_compare,
    rectilis_findings_count, rectilis_findings_free, rectilis_findings_summary,
    rectilis_index_close, rectilis_index_info, rectilis_index_open, rectilis_labels,
    rectilis_layer_name, rectilis_layer_names, rectilis_layers, rectilis_merge,
    rectilis_merged_layer, rectilis_place_after, rectilis_place_before, rectilis_place_info,
    rectilis_place_rule, rectilis_places_count, rectilis_places_free, rectilis_query_polygons,
    rectilis_region_area, rectilis_region_at_least_wide, rectilis_region_bbox,
    rectilis_region_components, rectilis_region_free, rectilis_region_gaps_narrower_than,
    rectilis_region_grown, rectilis_region_is_empty, rectilis_region_narrower_than,
    rectilis_region_not_enclosed_by, rectilis_region_opened, rectilis_region_perimeter,
    rectilis_region_rect_count, rectilis_region_rings, rectilis_region_shrunk,
    rectilis_region_transformed, rectilis_region_translated, rectilis_string_free,
    rectilis_top_cell, rectilis_top_cells, rectilis_version,
};
use rectilis::{
    RectilisFound, RectilisFoundKind, RectilisView, rectilis_locate, rectilis_located_at,
    rectilis_located_count, rectilis_located_free, rectilis_located_name, rectilis_view_cell,
    rectilis_view_free, rectilis_view_from_json, rectilis_view_list_append,
    rectilis_view_list_free, rectilis_view_list_new, rectilis_view_list_to_json, rectilis_view_of,
    rectilis_view_window,
};
use rectilis::{
    RectilisOctRegion, rectilis_boolean_oct, rectilis_oct_region_free,
    rectilis_oct_region_gaps_narrower_than,
};
use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, Polygon, Rectangle, Repetition,
    Text, Validation, WriteOptions, write_oasis,
};

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

/// The same with a datatype, for the tests that care which one a shape is on.
fn rect_on(layer: u64, datatype: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

/// Writes `name.oas` holding one cell TOP, and returns its path as a C string.
fn write_oas(dir: &Path, name: &str, elements: Vec<Element>) -> CString {
    write_oas_named(dir, name, vec![], elements)
}

/// The same, carrying OASIS LAYERNAME records (19): what a file's own layer names are.
fn write_oas_named(
    dir: &Path,
    name: &str,
    layer_names: Vec<rectilis_oasis::LayerName>,
    elements: Vec<Element>,
) -> CString {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names,
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    CString::new(path.to_str().unwrap()).unwrap()
}

/// A file whose top cell places a leaf at forty-five degrees, which the engine cannot put on the
/// database grid exactly - forty-five degrees multiplies every coordinate by the square root of
/// two - so it rounds and reports that it did.
fn write_turned_oas(dir: &Path, name: &str) -> CString {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            Cell {
                name: "LEAF".into(),
                elements: vec![
                    rectangle(1, 0, 0, 200, 200),
                    rectangle(1, 400, 400, 200, 200),
                ],
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP".into(),
                elements: vec![Element::Placement(Placement {
                    cell: NameRef::Name("LEAF".into()),
                    at: Point::new(1_000, 1_000),
                    flip: false,
                    magnification: 1.0,
                    angle_deg: 45.0,
                    repetition: None,
                    properties: vec![],
                })],
                properties: vec![],
                name_properties: vec![],
            },
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    CString::new(path.to_str().unwrap()).unwrap()
}

/// A file whose top cell places a leaf `copies` times by one explicit repetition, so a placement
/// search has to hold every offset of it at once.
fn write_repeated_oas(dir: &Path, name: &str, copies: i64) -> CString {
    let leaf = Cell {
        name: "LEAF".into(),
        elements: vec![rectangle(1, 0, 0, 200, 200)],
        properties: vec![],
        name_properties: vec![],
    };
    let top = Cell {
        name: "TOP".into(),
        elements: vec![Element::Placement(Placement {
            cell: NameRef::Name("LEAF".into()),
            at: Point::new(0, 0),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: Some(Repetition::Explicit {
                offsets: (0..copies)
                    .map(|i| Point::new(i * 300, (i % 7) * 300))
                    .collect(),
            }),
            properties: vec![],
        })],
        properties: vec![],
        name_properties: vec![],
    };
    write_cells(dir, name, vec![leaf, top])
}

/// `cells` as an OASIS file in `dir`, its names inline.
fn write_cells(dir: &Path, name: &str, cells: Vec<Cell>) -> CString {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    CString::new(path.to_str().unwrap()).unwrap()
}

/// The file's top cell, which these tests ask for by the engine rather than assuming an index.
unsafe fn top_of(handle: *mut RectilisIndex) -> u32 {
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut top = u32::MAX;
    assert!(unsafe { rectilis_top_cell(handle, &raw mut top, &raw mut err) });
    assert!(err.is_null());
    top
}

/// Opens a file, asserting it worked, and reports the error if it did not.
unsafe fn open(path: &CStr) -> *mut RectilisIndex {
    let mut err: *mut RectilisError = ptr::null_mut();
    let handle = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), 0, &raw mut err) };
    if handle.is_null() {
        let message = unsafe { CStr::from_ptr(rectilis_error_message(err)) }
            .to_string_lossy()
            .into_owned();
        unsafe { rectilis_error_free(err) };
        panic!("open failed: {message}");
    }
    assert!(err.is_null(), "an error was set on success");
    handle
}

#[test]
fn a_version_is_there_and_is_not_freed() {
    let version = unsafe { CStr::from_ptr(rectilis_version()) };
    assert!(!version.to_bytes().is_empty());
}

#[test]
fn a_file_opens_and_says_what_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 100, 60)]);
    let handle = unsafe { open(&path) };

    let mut info = RectilisInfo {
        meters_per_dbu: 0.0,
        user_units_per_dbu: 0.0,
        cell_count: 0,
        format: 0,
    };
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe { rectilis_index_info(handle, &raw mut info, &raw mut err) });
    assert_eq!(info.format, 2, "OASIS");
    assert!(info.meters_per_dbu > 0.0);
    assert!(info.cell_count >= 1);

    unsafe { rectilis_index_close(handle) };
}

#[test]
fn a_cell_is_found_by_name_and_names_itself_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 100, 60)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();

    let mut top = u32::MAX;
    assert!(unsafe { rectilis_top_cell(handle, &raw mut top, &raw mut err) });

    let mut by_name = u32::MAX;
    let name = CString::new("TOP").unwrap();
    assert!(unsafe {
        rectilis_cell_by_name(handle, name.as_ptr(), &raw mut by_name, &raw mut err)
    });
    assert_eq!(by_name, top);

    let back = unsafe { rectilis_cell_name(handle, top, &raw mut err) };
    assert!(!back.is_null());
    assert_eq!(unsafe { CStr::from_ptr(back) }.to_str().unwrap(), "TOP");
    unsafe { rectilis_string_free(back) };

    let mut bbox = RectilisRect {
        x1: 0,
        y1: 0,
        x2: 0,
        y2: 0,
    };
    assert!(unsafe { rectilis_cell_bbox(handle, top, &raw mut bbox, &raw mut err) });
    assert_eq!((bbox.x1, bbox.y1, bbox.x2, bbox.y2), (0, 0, 100, 60));

    unsafe { rectilis_index_close(handle) };
}

/// One polygon as the callback handed it over: its layer, its datatype and its points.
struct Handed {
    layer: u64,
    datatype: u64,
    points: Vec<(i64, i64)>,
}

/// What the callback is handed, so a test can look at it.
#[derive(Default)]
struct Seen {
    polygons: Vec<Handed>,
    /// Set to stop the walk after this many.
    stop_after: Option<usize>,
}

unsafe extern "C" fn collect(
    user: *mut c_void,
    layer: u64,
    datatype: u64,
    xy: *const i64,
    points: usize,
) -> bool {
    let seen = unsafe { &mut *user.cast::<Seen>() };
    let flat = unsafe { std::slice::from_raw_parts(xy, points * 2) };
    let points = flat.chunks(2).map(|c| (c[0], c[1])).collect();
    seen.polygons.push(Handed {
        layer,
        datatype,
        points,
    });
    seen.stop_after.is_none_or(|n| seen.polygons.len() < n)
}

#[test]
fn a_query_hands_every_polygon_to_the_callback() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![rectangle(1, 0, 0, 100, 60), rectangle(2, 500, 0, 10, 10)],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut seen = Seen::default();
    assert!(unsafe {
        rectilis_query_polygons(
            handle,
            0,
            ptr::null(),
            false,
            Some(collect),
            (&raw mut seen).cast(),
            &raw mut err,
        )
    });
    assert_eq!(seen.polygons.len(), 2);
    let layers: Vec<u64> = seen.polygons.iter().map(|p| p.layer).collect();
    assert!(layers.contains(&1) && layers.contains(&2));
    for handed in &seen.polygons {
        assert!(handed.points.len() >= 4, "{:?}", handed.points);
        assert_eq!(handed.datatype, 0);
    }
    unsafe { rectilis_index_close(handle) };
}

#[test]
fn a_region_bounds_the_query_and_the_callback_can_stop_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![
            rectangle(1, 0, 0, 10, 10),
            rectangle(1, 50, 0, 10, 10),
            rectangle(1, 5_000, 0, 10, 10),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();

    let near = RectilisRect {
        x1: -5,
        y1: -5,
        x2: 100,
        y2: 100,
    };
    let mut seen = Seen::default();
    assert!(unsafe {
        rectilis_query_polygons(
            handle,
            0,
            &raw const near,
            false,
            Some(collect),
            (&raw mut seen).cast(),
            &raw mut err,
        )
    });
    assert_eq!(seen.polygons.len(), 2, "the far one is outside the region");

    let mut one = Seen {
        stop_after: Some(1),
        ..Seen::default()
    };
    assert!(unsafe {
        rectilis_query_polygons(
            handle,
            0,
            ptr::null(),
            false,
            Some(collect),
            (&raw mut one).cast(),
            &raw mut err,
        )
    });
    assert_eq!(one.polygons.len(), 1, "false stopped it");
    unsafe { rectilis_index_close(handle) };
}

unsafe extern "C" fn note_layer(
    user: *mut c_void,
    layer: u64,
    _datatype: u64,
    area: u64,
    _at: RectilisRect,
) -> bool {
    let out = unsafe { &mut *user.cast::<Vec<(u64, u64)>>() };
    out.push((layer, area));
    true
}

#[test]
fn two_files_are_compared_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", vec![rectangle(1, 50, 0, 100, 100)]);
    let first = unsafe { open(&a) };
    let second = unsafe { open(&b) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut summary = RectilisDiffSummary {
        area: 0,
        layers: 0,
        regions_compared: 0,
        regions_skipped: 0,
        complete: 0,
        skipped_identical: 0,
        rounded_cells: 0,
    };
    let mut layers: Vec<(u64, u64)> = Vec::new();
    assert!(unsafe {
        rectilis_diff(
            first,
            0,
            second,
            0,
            ptr::null(),
            ptr::null(),
            Some(note_layer),
            (&raw mut layers).cast(),
            &raw mut summary,
            &raw mut err,
        )
    });
    assert_eq!(summary.area, 2 * 50 * 100);
    assert_eq!(summary.layers, 1);
    assert_eq!(summary.complete, 1);
    assert_eq!(summary.skipped_identical, 0);
    assert_eq!(layers, vec![(1, 2 * 50 * 100)]);

    // The same file against itself: answered at once, and the options are read.
    let same = unsafe { open(&a) };
    let options = RectilisDiffOptions {
        region_side: 0,
        sliver: 0,
        no_skip_identical: 0,
        no_skip_shared: 0,
        layers: ptr::null(),
        layer_count: 0,
    };
    let mut clean = summary;
    assert!(unsafe {
        rectilis_diff(
            first,
            0,
            same,
            0,
            ptr::null(),
            &raw const options,
            None,
            ptr::null_mut(),
            &raw mut clean,
            &raw mut err,
        )
    });
    assert_eq!(clean.area, 0);
    assert_eq!(clean.skipped_identical, 1);
    assert_eq!(clean.regions_compared, 0);

    unsafe {
        rectilis_index_close(first);
        rectilis_index_close(second);
        rectilis_index_close(same);
    }
}

// ---------------------------------------------------------------------------------------
// What the boundary refuses.
// ---------------------------------------------------------------------------------------

/// Reads and releases an error, giving its message.
unsafe fn message(err: *mut RectilisError) -> String {
    assert!(!err.is_null(), "no error was reported");
    let text = unsafe { CStr::from_ptr(rectilis_error_message(err)) }
        .to_string_lossy()
        .into_owned();
    unsafe { rectilis_error_free(err) };
    text
}

/// Reads and releases an error, giving its code, its exit code and whether it is a limit.
unsafe fn coded(err: *mut RectilisError) -> (String, i32, bool) {
    assert!(!err.is_null(), "no error was reported");
    let code = unsafe { CStr::from_ptr(rectilis_error_code(err)) }
        .to_string_lossy()
        .into_owned();
    let exit = unsafe { rectilis_error_exit_code(err) };
    let mut hit = RectilisLimit {
        name: ptr::null(),
        limit: 7,
        need: 7,
        has_need: true,
        need_at_least: true,
        suggested: 7,
        has_suggested: true,
    };
    let is_limit = unsafe { rectilis_error_limit(err, &raw mut hit) };
    if !is_limit {
        assert!(
            hit.name.is_null() && hit.limit == 7,
            "the output was written"
        );
    }
    unsafe { rectilis_error_free(err) };
    (code, exit, is_limit)
}

/// Each kind of failure a caller can provoke answers with its own code, and with the exit code
/// the command line gives the same failure.
#[test]
fn a_failure_carries_its_code_and_its_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let mut err: *mut RectilisError = ptr::null_mut();

    assert!(unsafe { rectilis_index_open(ptr::null(), ptr::null(), 0, &raw mut err) }.is_null());
    assert_eq!(
        unsafe { coded(err) },
        ("null_argument".to_string(), 1, false)
    );

    let rubbish = dir.path().join("rubbish.oas");
    fs::write(&rubbish, b"not a layout at all").unwrap();
    let rubbish = CString::new(rubbish.to_str().unwrap()).unwrap();
    let opened = unsafe { rectilis_index_open(rubbish.as_ptr(), ptr::null(), 0, &raw mut err) };
    assert!(opened.is_null());
    assert_eq!(unsafe { coded(err) }, ("unsupported".to_string(), 2, false));

    let missing = CString::new(dir.path().join("missing.oas").to_str().unwrap()).unwrap();
    let opened = unsafe { rectilis_index_open(missing.as_ptr(), ptr::null(), 0, &raw mut err) };
    assert!(opened.is_null());
    assert_eq!(unsafe { coded(err) }, ("io".to_string(), 3, false));

    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 10, 10)]);
    let handle = unsafe { open(&path) };
    let mut id = u32::MAX;
    let name = CString::new("NOT_THERE").unwrap();
    assert!(!unsafe { rectilis_cell_by_name(handle, name.as_ptr(), &raw mut id, &raw mut err) });
    assert_eq!(
        unsafe { coded(err) },
        ("unknown_cell".to_string(), 1, false)
    );
    unsafe { rectilis_index_close(handle) };

    let diamond = [10i64, 0, 0, 10, -10, 0, 0, -10];
    let points = [4usize];
    let merged = unsafe { rectilis_merge(diamond.as_ptr(), points.as_ptr(), 1, &raw mut err) };
    assert!(merged.is_null());
    assert_eq!(
        unsafe { coded(err) },
        ("not_rectilinear".to_string(), 2, false)
    );
}

/// The three readers take a null error rather than dereference one.
#[test]
fn the_readers_of_an_error_take_null() {
    let code = unsafe { CStr::from_ptr(rectilis_error_code(ptr::null())) };
    assert_eq!(code.to_str().unwrap(), "null_argument");
    assert_eq!(unsafe { rectilis_error_exit_code(ptr::null()) }, 1);
    assert!(!unsafe { rectilis_error_limit(ptr::null(), ptr::null_mut()) });
}

#[test]
fn a_null_pointer_is_an_error_and_never_a_dereference() {
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe { rectilis_index_open(ptr::null(), ptr::null(), 0, &raw mut err) }.is_null());
    assert!(unsafe { message(err) }.contains("null"));

    let mut err: *mut RectilisError = ptr::null_mut();
    let mut info = RectilisInfo {
        meters_per_dbu: 0.0,
        user_units_per_dbu: 0.0,
        cell_count: 0,
        format: 0,
    };
    assert!(!unsafe { rectilis_index_info(ptr::null(), &raw mut info, &raw mut err) });
    assert!(unsafe { message(err) }.contains("null"));

    // A null output is refused rather than written to.
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 10, 10)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(!unsafe { rectilis_index_info(handle, ptr::null_mut(), &raw mut err) });
    assert!(unsafe { message(err) }.contains("null"));
    unsafe { rectilis_index_close(handle) };
}

#[test]
fn freeing_null_is_allowed() {
    unsafe {
        rectilis_index_close(ptr::null_mut());
        rectilis_error_free(ptr::null_mut());
        rectilis_string_free(ptr::null_mut());
    }
}

#[test]
fn an_error_can_be_ignored_by_passing_null_for_it() {
    assert!(unsafe { rectilis_index_open(ptr::null(), ptr::null(), 0, ptr::null_mut()) }.is_null());
}

#[test]
fn a_file_that_is_not_a_layout_is_an_error_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rubbish.oas");
    fs::write(&path, b"not a layout at all").unwrap();
    let path = CString::new(path.to_str().unwrap()).unwrap();
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), 0, &raw mut err) }.is_null());
    assert!(unsafe { message(err) }.contains("rubbish.oas"));
}

#[test]
fn an_unknown_cell_is_an_error_and_not_a_wrong_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 10, 10)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut id = u32::MAX;
    let missing = CString::new("NOT_THERE").unwrap();
    assert!(!unsafe { rectilis_cell_by_name(handle, missing.as_ptr(), &raw mut id, &raw mut err) });
    assert!(unsafe { message(err) }.contains("NOT_THERE"));
    assert_eq!(id, u32::MAX, "the output was not written");
    unsafe { rectilis_index_close(handle) };
}

/// A placement search held to a budget too small for it says so in numbers, as every other
/// limit does: its name, the bytes allowed and the bytes it needed at least. The least budget,
/// 64 MiB, allows a go-to 4 MiB, which 300,000 offsets of one repetition do not fit in.
#[test]
fn a_go_to_over_its_budget_carries_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_repeated_oas(dir.path(), "repeated", 300_000);
    let budget = 64 << 20;
    let mut err: *mut RectilisError = ptr::null_mut();
    let index = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), budget, &raw mut err) };
    assert!(
        !index.is_null() && err.is_null(),
        "the least budget did not open"
    );
    let found = unsafe { rectilis_locate(index, ptr::null(), c"LEAF".as_ptr(), &raw mut err) };
    assert!(found.is_null());
    let code = unsafe { CStr::from_ptr(rectilis_error_code(err)) };
    assert_eq!(code.to_str().unwrap(), "budget_exceeded");
    let said = unsafe { CStr::from_ptr(rectilis_error_message(err)) }.to_string_lossy();
    assert!(
        !said.contains("--memory-budget"),
        "C was told of the command line's option: {said}"
    );
    let mut hit = RectilisLimit {
        name: ptr::null(),
        limit: 0,
        need: 0,
        has_need: false,
        need_at_least: false,
        suggested: 0,
        has_suggested: false,
    };
    assert!(
        unsafe { rectilis_error_limit(err, &raw mut hit) },
        "no limit"
    );
    let name = unsafe { CStr::from_ptr(hit.name) };
    assert_eq!(name.to_str().unwrap(), "search_bytes");
    assert_eq!(hit.limit, budget / 16);
    assert!(hit.has_need && hit.need_at_least && hit.need > hit.limit);
    unsafe {
        rectilis_error_free(err);
        rectilis_index_close(index);
    }
}

/// A budget under the least a caller may give is refused where the command line refuses it, at
/// the open, and whether or not the index is already built, so the answer does not depend on
/// which files happen to be on disk.
#[test]
fn a_budget_under_the_least_is_refused_whether_or_not_the_index_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 10, 10)]);
    let least: u64 = 64 << 20;
    for built in [false, true] {
        if built {
            unsafe { rectilis_index_close(open(&path)) };
        }
        for budget in [1, 16 << 20, least - 1] {
            let mut err: *mut RectilisError = ptr::null_mut();
            let index =
                unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), budget, &raw mut err) };
            assert!(index.is_null(), "{budget} bytes opened (built: {built})");
            let mut hit = RectilisLimit {
                name: ptr::null(),
                limit: 0,
                need: 0,
                has_need: false,
                need_at_least: true,
                suggested: 0,
                has_suggested: false,
            };
            assert!(unsafe { rectilis_error_limit(err, &raw mut hit) });
            let name = unsafe { CStr::from_ptr(hit.name) }
                .to_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                (name.as_str(), hit.limit, hit.need, hit.need_at_least),
                ("memory_budget", budget, least, false)
            );
            assert!(hit.has_need && hit.has_suggested && hit.suggested == least);
            assert_eq!(
                unsafe { coded(err) },
                ("memory_budget_too_small".to_string(), 1, true)
            );
        }
        let mut err: *mut RectilisError = ptr::null_mut();
        let index = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), least, &raw mut err) };
        assert!(
            !index.is_null() && err.is_null(),
            "the least budget did not open"
        );
        unsafe { rectilis_index_close(index) };
    }
}

/// A cell id the index does not have is the caller's mistake, so it is refused as an argument
/// and never reported as a damaged index.
#[test]
fn a_cell_id_out_of_range_is_an_invalid_argument() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 10, 10)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe { rectilis_cell_name(handle, 7, &raw mut err) }.is_null());
    assert_eq!(
        unsafe { coded(err) },
        ("invalid_argument".to_string(), 1, false)
    );
    unsafe { rectilis_index_close(handle) };
}

#[test]
fn a_null_callback_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 10, 10)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(!unsafe {
        rectilis_query_polygons(
            handle,
            0,
            ptr::null(),
            false,
            None,
            ptr::null_mut(),
            &raw mut err,
        )
    });
    assert!(unsafe { message(err) }.contains("callback"));
    unsafe { rectilis_index_close(handle) };
}

/// A `const char*` that is not UTF-8 is refused, not guessed at.
#[test]
fn a_path_that_is_not_utf8_is_refused() {
    let bytes = CString::new(vec![0x66_u8, 0xFF, 0x2E, 0x6F, 0x61, 0x73]).unwrap();
    let mut err: *mut RectilisError = ptr::null_mut();
    let handle = unsafe {
        rectilis_index_open(
            bytes.as_ptr().cast::<c_char>(),
            ptr::null(),
            0,
            &raw mut err,
        )
    };
    assert!(handle.is_null());
    assert!(unsafe { message(err) }.contains("UTF-8"));
}

// ---------------------------------------------------------------------------------------
// Regions through the ABI.
// ---------------------------------------------------------------------------------------

/// A square as the flat form the ABI takes: every coordinate, x then y.
fn square_xy(x: i64, y: i64, side: i64) -> Vec<i64> {
    vec![x, y, x + side, y, x + side, y + side, x, y + side]
}

/// Builds a region from one polygon, asserting it worked.
unsafe fn merged(xy: &[i64]) -> *mut RectilisRegion {
    let rings = [xy.len() / 2];
    let mut err: *mut RectilisError = ptr::null_mut();
    let handle = unsafe { rectilis_merge(xy.as_ptr(), rings.as_ptr(), rings.len(), &raw mut err) };
    assert!(!handle.is_null(), "{}", unsafe { message(err) });
    handle
}

unsafe fn area_of(region: *const RectilisRegion) -> u64 {
    let mut out = 0;
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe { rectilis_region_area(region, &raw mut out, &raw mut err) });
    out
}

#[test]
fn polygons_are_merged_and_measured_through_the_abi() {
    let mut xy = square_xy(0, 0, 100);
    xy.extend(square_xy(100, 0, 100));
    let rings = [4_usize, 4];
    let mut err: *mut RectilisError = ptr::null_mut();
    let region = unsafe { rectilis_merge(xy.as_ptr(), rings.as_ptr(), rings.len(), &raw mut err) };
    assert!(!region.is_null(), "{}", unsafe { message(err) });

    assert_eq!(unsafe { area_of(region) }, 200 * 100);
    let mut perimeter = 0;
    assert!(unsafe { rectilis_region_perimeter(region, &raw mut perimeter, &raw mut err) });
    assert_eq!(
        perimeter,
        2 * (200 + 100),
        "the shared edge is not boundary"
    );
    assert!(!unsafe { rectilis_region_is_empty(region) });
    assert_eq!(
        unsafe { rectilis_region_rect_count(region) },
        1,
        "one rectangle, not two"
    );

    let mut bbox = RectilisRect {
        x1: 0,
        y1: 0,
        x2: 0,
        y2: 0,
    };
    assert!(unsafe { rectilis_region_bbox(region, &raw mut bbox, &raw mut err) });
    assert_eq!((bbox.x1, bbox.y1, bbox.x2, bbox.y2), (0, 0, 200, 100));

    unsafe { rectilis_region_free(region) };
}

#[test]
fn the_four_boolean_operations_through_the_abi() {
    let a = square_xy(0, 0, 100);
    let b = square_xy(50, 0, 100);
    let rings = [4_usize];
    for (op, expected) in [
        (RectilisBoolOp::And, 50 * 100),
        (RectilisBoolOp::Or, 150 * 100),
        (RectilisBoolOp::Not, 50 * 100),
        (RectilisBoolOp::Xor, 2 * 50 * 100),
    ] {
        let mut err: *mut RectilisError = ptr::null_mut();
        let region = unsafe {
            rectilis_boolean(
                a.as_ptr(),
                rings.as_ptr(),
                1,
                b.as_ptr(),
                rings.as_ptr(),
                1,
                op,
                &raw mut err,
            )
        };
        assert!(!region.is_null(), "{}", unsafe { message(err) });
        assert_eq!(unsafe { area_of(region) }, expected);
        unsafe { rectilis_region_free(region) };
    }
}

#[test]
fn a_polygon_that_is_not_rectilinear_is_refused_by_name() {
    let triangle = [0_i64, 0, 100, 0, 0, 100];
    let rings = [3_usize];
    let mut err: *mut RectilisError = ptr::null_mut();
    let region = unsafe { rectilis_merge(triangle.as_ptr(), rings.as_ptr(), 1, &raw mut err) };
    assert!(region.is_null());
    let said = unsafe { message(err) };
    assert!(said.contains("horizontal"), "{said}");
}

#[test]
fn sizing_and_the_rules_through_the_abi() {
    let mut err: *mut RectilisError = ptr::null_mut();
    let pad = unsafe { merged(&square_xy(0, 0, 100)) };

    let grown = unsafe { rectilis_region_grown(pad, 10, &raw mut err) };
    assert_eq!(unsafe { area_of(grown) }, 120 * 120);
    let shrunk = unsafe { rectilis_region_shrunk(pad, 10, &raw mut err) };
    assert_eq!(unsafe { area_of(shrunk) }, 80 * 80);

    // A strip one unit across is a sliver and opening at one removes it.
    let strip = unsafe { merged(&[0, 0, 1_000, 0, 1_000, 1, 0, 1]) };
    let opened = unsafe { rectilis_region_opened(strip, 1, &raw mut err) };
    assert!(unsafe { rectilis_region_is_empty(opened) });

    // The width rule.
    let wide = unsafe { rectilis_region_at_least_wide(pad, 100, &raw mut err) };
    assert_eq!(unsafe { area_of(wide) }, 100 * 100);
    let too_wide = unsafe { rectilis_region_at_least_wide(pad, 101, &raw mut err) };
    assert!(unsafe { rectilis_region_is_empty(too_wide) });
    let thin = unsafe { rectilis_region_narrower_than(strip, 2, &raw mut err) };
    assert_eq!(unsafe { area_of(thin) }, 1_000);

    // The spacing rule needs a box saying where the world ends, and says so when it has none,
    // by the code every other null pointer has.
    let gap_rule = unsafe { rectilis_region_gaps_narrower_than(pad, 5, ptr::null(), &raw mut err) };
    assert!(gap_rule.is_null());
    let said = unsafe { CStr::from_ptr(rectilis_error_message(err)) }.to_string_lossy();
    assert!(said.contains("world ends"), "{said}");
    assert_eq!(
        unsafe { coded(err) },
        ("null_argument".to_string(), 1, false)
    );
    err = ptr::null_mut();
    let diamond: [i64; 8] = [10, 0, 0, 10, -10, 0, 0, -10];
    let points = [4usize];
    let oct: *mut RectilisOctRegion = unsafe {
        rectilis_boolean_oct(
            diamond.as_ptr(),
            points.as_ptr(),
            1,
            diamond.as_ptr(),
            points.as_ptr(),
            1,
            RectilisBoolOp::And,
            &raw mut err,
        )
    };
    assert!(!oct.is_null() && err.is_null());
    let oct_rule =
        unsafe { rectilis_oct_region_gaps_narrower_than(oct, 5, ptr::null(), &raw mut err) };
    assert!(oct_rule.is_null());
    assert_eq!(
        unsafe { coded(err) },
        ("null_argument".to_string(), 1, false),
        "the two spacing rules refuse a null box differently"
    );
    unsafe { rectilis_oct_region_free(oct) };

    // The enclosure rule.
    let via = unsafe { merged(&square_xy(40, 40, 20)) };
    let safe = unsafe { rectilis_region_not_enclosed_by(via, pad, 20, &raw mut err) };
    assert!(unsafe { rectilis_region_is_empty(safe) });
    let tight = unsafe { rectilis_region_not_enclosed_by(via, pad, 41, &raw mut err) };
    assert!(!unsafe { rectilis_region_is_empty(tight) });

    for handle in [
        pad, grown, shrunk, strip, opened, wide, too_wide, thin, via, safe, tight,
    ] {
        unsafe { rectilis_region_free(handle) };
    }
}

#[test]
fn moving_and_turning_through_the_abi() {
    let mut err: *mut RectilisError = ptr::null_mut();
    let r = unsafe { merged(&[0, 0, 100, 0, 100, 60, 0, 60]) };

    let moved = unsafe { rectilis_region_translated(r, 10, -5, &raw mut err) };
    let mut bbox = RectilisRect {
        x1: 0,
        y1: 0,
        x2: 0,
        y2: 0,
    };
    assert!(unsafe { rectilis_region_bbox(moved, &raw mut bbox, &raw mut err) });
    assert_eq!((bbox.x1, bbox.y1, bbox.x2, bbox.y2), (10, -5, 110, 55));

    let turned = unsafe { rectilis_region_transformed(r, 90, false, 1, &raw mut err) };
    assert_eq!(unsafe { area_of(turned) }, unsafe { area_of(r) });

    // A turn a region cannot hold is an error that says why.
    let diamond = unsafe { rectilis_region_transformed(r, 45, false, 1, &raw mut err) };
    assert!(diamond.is_null());
    assert!(unsafe { message(err) }.contains("right angle"));

    for handle in [r, moved, turned] {
        unsafe { rectilis_region_free(handle) };
    }
}

unsafe extern "C" fn count_ring(user: *mut c_void, xy: *const i64, points: usize) -> bool {
    let seen = unsafe { &mut *user.cast::<Vec<i64>>() };
    assert!(points >= 4);
    let flat = unsafe { std::slice::from_raw_parts(xy, points * 2) };
    // Twice the signed area, so a hole comes out negative.
    let mut twice = 0i64;
    for i in 0..points {
        let (ax, ay) = (flat[i * 2], flat[i * 2 + 1]);
        let j = (i + 1) % points;
        let (bx, by) = (flat[j * 2], flat[j * 2 + 1]);
        twice += ax * by - bx * ay;
    }
    seen.push(twice);
    true
}

#[test]
fn a_regions_outline_comes_back_as_rings_with_the_hole_wound_the_other_way() {
    let outer = square_xy(0, 0, 100);
    let hole = square_xy(25, 25, 50);
    let rings = [4_usize];
    let mut err: *mut RectilisError = ptr::null_mut();
    let donut = unsafe {
        rectilis_boolean(
            outer.as_ptr(),
            rings.as_ptr(),
            1,
            hole.as_ptr(),
            rings.as_ptr(),
            1,
            RectilisBoolOp::Not,
            &raw mut err,
        )
    };
    assert!(!donut.is_null(), "{}", unsafe { message(err) });
    let mut signed: Vec<i64> = Vec::new();
    assert!(unsafe {
        rectilis_region_rings(
            donut,
            Some(count_ring),
            (&raw mut signed).cast(),
            &raw mut err,
        )
    });
    assert_eq!(signed.len(), 2);
    assert_eq!(signed.iter().filter(|a| **a > 0).count(), 1, "one outer");
    assert_eq!(signed.iter().filter(|a| **a < 0).count(), 1, "one hole");
    let total: i64 = signed.iter().sum();
    assert_eq!(total, 2 * i64::try_from(unsafe { area_of(donut) }).unwrap());
    unsafe { rectilis_region_free(donut) };
}

#[test]
fn a_layer_of_a_file_is_merged_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![
            rectangle(1, 0, 0, 100, 100),
            rectangle(1, 100, 0, 100, 100),
            rectangle(2, 0, 500, 10, 10),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let metal = unsafe { rectilis_merged_layer(handle, 0, 1, 0, ptr::null(), &raw mut err) };
    assert!(!metal.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { area_of(metal) }, 200 * 100);
    assert_eq!(
        unsafe { rectilis_region_rect_count(metal) },
        1,
        "the two abutting rectangles merged"
    );
    // A layer that is not there is an empty region, not an error.
    let absent = unsafe { rectilis_merged_layer(handle, 0, 99, 0, ptr::null(), &raw mut err) };
    assert!(!absent.is_null());
    assert!(unsafe { rectilis_region_is_empty(absent) });
    unsafe {
        rectilis_region_free(metal);
        rectilis_region_free(absent);
        rectilis_index_close(handle);
    }
}

#[test]
fn a_region_splits_into_its_connected_pieces_through_the_abi() {
    let mut xy = square_xy(0, 0, 100);
    xy.extend(square_xy(200, 0, 100));
    let rings = [4_usize, 4];
    let mut err: *mut RectilisError = ptr::null_mut();
    let apart = unsafe { rectilis_merge(xy.as_ptr(), rings.as_ptr(), 2, &raw mut err) };
    assert!(!apart.is_null(), "{}", unsafe { message(err) });

    let pieces = unsafe { rectilis_region_components(apart, &raw mut err) };
    assert!(!pieces.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_components_count(pieces) }, 2);
    let mut total = 0;
    let mut boxes: Vec<(i64, i64)> = Vec::new();
    for i in 0..unsafe { rectilis_components_count(pieces) } {
        let piece = unsafe { rectilis_components_at(pieces, i, &raw mut err) };
        assert!(!piece.is_null(), "{}", unsafe { message(err) });
        // A piece is a region, so every region call works on it.
        assert_eq!(unsafe { rectilis_region_rect_count(piece) }, 1);
        total += unsafe { area_of(piece) };
        let mut b = RectilisRect {
            x1: 0,
            y1: 0,
            x2: 0,
            y2: 0,
        };
        assert!(unsafe { rectilis_region_bbox(piece, &raw mut b, &raw mut err) });
        boxes.push((b.x1, b.x2));
    }
    assert_eq!(
        total,
        unsafe { area_of(apart) },
        "the pieces fill the region"
    );
    boxes.sort_unstable();
    assert_eq!(boxes, vec![(0, 100), (200, 300)]);

    // Past the end is an error saying how many there are, not a wrong answer.
    assert!(
        unsafe { rectilis_components_at(pieces, 2, &raw mut err) }.is_null(),
        "there is no third piece"
    );
    assert!(unsafe { message(err) }.contains("splits into 2"));
    unsafe { rectilis_components_free(pieces) };

    // Connected as closed sets, so a shared corner is one piece. A search for a shared edge
    // would answer two here, and would report one pinched channel as two violations.
    let mut xy = square_xy(0, 0, 100);
    xy.extend(square_xy(100, 100, 100));
    let corner = unsafe { rectilis_merge(xy.as_ptr(), rings.as_ptr(), 2, &raw mut err) };
    assert!(!corner.is_null(), "{}", unsafe { message(err) });
    let one = unsafe { rectilis_region_components(corner, &raw mut err) };
    assert!(!one.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_components_count(one) }, 1);
    assert_eq!(
        unsafe { area_of(rectilis_components_at(one, 0, &raw mut err)) },
        unsafe { area_of(corner) }
    );
    unsafe { rectilis_components_free(one) };

    unsafe { rectilis_region_free(apart) };
    unsafe { rectilis_region_free(corner) };
}

#[test]
fn a_null_components_handle_holds_nothing_and_freeing_it_is_allowed() {
    assert_eq!(unsafe { rectilis_components_count(ptr::null()) }, 0);
    unsafe { rectilis_components_free(ptr::null_mut()) };
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe { rectilis_components_at(ptr::null(), 0, &raw mut err) }.is_null());
    assert!(unsafe { message(err) }.contains("null"));
    assert!(unsafe { rectilis_region_components(ptr::null(), &raw mut err) }.is_null());
    assert!(unsafe { message(err) }.contains("null"));
}

#[test]
fn a_null_region_is_empty_and_freeing_it_is_allowed() {
    assert!(unsafe { rectilis_region_is_empty(ptr::null()) });
    assert_eq!(unsafe { rectilis_region_rect_count(ptr::null()) }, 0);
    unsafe { rectilis_region_free(ptr::null_mut()) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut out = 0;
    assert!(!unsafe { rectilis_region_area(ptr::null(), &raw mut out, &raw mut err) });
    assert!(unsafe { message(err) }.contains("null"));
}

#[test]
fn asking_for_an_exact_query_refuses_a_rounded_one_and_leaves_the_rest_alone() {
    // The engine rounds geometry under any placement that cannot carry a database unit onto a
    // database unit - a turn off the quadrant, a magnification that is not whole, a displacement
    // that is not whole - and says so.
    // `exact` asks to be told; it does not ask for a better answer, there being none to compute.
    // Both halves are tested, because a flag that refuses everywhere is as useless as one that
    // never fires.
    let dir = tempfile::tempdir().unwrap();
    let turned = write_turned_oas(dir.path(), "turned");
    let handle = unsafe { open(&turned) };
    let mut err: *mut RectilisError = ptr::null_mut();

    let mut lax = Seen::default();
    assert!(unsafe {
        rectilis_query_polygons(
            handle,
            top_of(handle),
            ptr::null(),
            false,
            Some(collect),
            (&raw mut lax).cast(),
            &raw mut err,
        )
    });
    assert!(!lax.polygons.is_empty(), "the default must keep answering");

    let mut strict = Seen::default();
    assert!(!unsafe {
        rectilis_query_polygons(
            handle,
            top_of(handle),
            ptr::null(),
            true,
            Some(collect),
            (&raw mut strict).cast(),
            &raw mut err,
        )
    });
    let message = unsafe { message(err) };
    assert!(
        message.contains("rounded"),
        "the refusal must say why: {message}"
    );
    assert_eq!(
        strict.polygons.len(),
        lax.polygons.len(),
        "the polygons are delivered first and the refusal comes after the walk"
    );
    unsafe { rectilis_index_close(handle) };

    // And a file with no turned placement is unaffected by the flag.
    let straight = write_oas(dir.path(), "straight", vec![rectangle(1, 0, 0, 100, 100)]);
    let handle = unsafe { open(&straight) };
    let mut both = [Seen::default(), Seen::default()];
    for (i, exact) in [false, true].into_iter().enumerate() {
        assert!(unsafe {
            rectilis_query_polygons(
                handle,
                top_of(handle),
                ptr::null(),
                exact,
                Some(collect),
                (&raw mut both[i]).cast(),
                &raw mut err,
            )
        });
    }
    assert_eq!(
        both[0].polygons.len(),
        both[1].polygons.len(),
        "the flag changes nothing where nothing was rounded"
    );
    assert!(!both[0].polygons.is_empty());
    unsafe { rectilis_index_close(handle) };
}

#[test]
fn a_walk_the_caller_stopped_cannot_answer_whether_it_was_exact() {
    // The engine reports its rounding at the end of a walk, so a walk the callback stopped has not
    // been told whether it rounded. Answering success there would be a promise kept by luck: the
    // caller asked to be told and would have been told nothing. A review found it.
    let dir = tempfile::tempdir().unwrap();
    let turned = write_turned_oas(dir.path(), "stopped");
    let handle = unsafe { open(&turned) };
    let mut err: *mut RectilisError = ptr::null_mut();

    let mut one = Seen {
        stop_after: Some(1),
        ..Seen::default()
    };
    assert!(!unsafe {
        rectilis_query_polygons(
            handle,
            top_of(handle),
            ptr::null(),
            true,
            Some(collect),
            (&raw mut one).cast(),
            &raw mut err,
        )
    });
    let message = unsafe { message(err) };
    assert!(
        message.contains("stopped"),
        "the refusal must say it could not be checked, not that it rounded: {message}"
    );
    assert_eq!(
        one.polygons.len(),
        1,
        "the one polygon asked for is still delivered"
    );

    // Without `exact` a stopped walk is an ordinary success, as it always was.
    let mut again = Seen {
        stop_after: Some(1),
        ..Seen::default()
    };
    assert!(unsafe {
        rectilis_query_polygons(
            handle,
            top_of(handle),
            ptr::null(),
            false,
            Some(collect),
            (&raw mut again).cast(),
            &raw mut err,
        )
    });
    unsafe { rectilis_index_close(handle) };
}

// ---------------------------------------------------------------------------------------
// The checks.
// ---------------------------------------------------------------------------------------

/// A spacing rule, as C writes one.
fn space(layer: u64, datatype: u64, units: u64) -> RectilisRule {
    RectilisRule {
        kind: RectilisRuleKind::Space,
        layer,
        datatype,
        by_layer: 0,
        by_datatype: 0,
        units,
    }
}

fn area_rule(layer: u64, datatype: u64, units: u64) -> RectilisRule {
    RectilisRule {
        kind: RectilisRuleKind::Area,
        layer,
        datatype,
        by_layer: 0,
        by_datatype: 0,
        units,
    }
}

/// Counts the rings handed to a callback and checks each closes a shape rather than a line.
unsafe extern "C" fn count_rings(user: *mut c_void, xy: *const i64, points: usize) -> bool {
    assert!(points >= 3, "a ring of {points} points is not a shape");
    assert!(!xy.is_null());
    // SAFETY: the library promises `user` is the counter this test passed in.
    unsafe { *(user as *mut usize) += 1 };
    true
}

/// A summary of a findings handle, or the message the call failed with.
unsafe fn summary_of(found: *const rectilis::RectilisFindings) -> RectilisCheckSummary {
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut out = RectilisCheckSummary {
        rules: 0,
        findings: 0,
        regions: 0,
        fused: 0,
        checked: RectilisRect {
            x1: 0,
            y1: 0,
            x2: 0,
            y2: 0,
        },
        stopped: 0,
        clean: 0,
    };
    assert!(
        unsafe { rectilis_findings_summary(found, &raw mut out, &raw mut err) },
        "{}",
        unsafe { message(err) }
    );
    out
}

/// A cell with no box and no box given is refused with the code every surface gives it.
#[test]
fn a_check_of_a_cell_with_no_box_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "empty", vec![]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50)];
    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };
    assert!(found.is_null());
    assert_eq!(
        unsafe { CStr::from_ptr(rectilis_error_code(err)) }.to_str(),
        Ok("invalid_argument")
    );
    assert_eq!(unsafe { rectilis_error_exit_code(err) }, 1);
    unsafe { rectilis_error_free(err) };
    unsafe { rectilis_index_close(handle) };
}

/// A violation found through the boundary carries everything a caller needs to act on it: which
/// rule, how much area, where, and its own outline.
#[test]
fn a_file_is_checked_against_a_rule_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![rectangle(1, 0, 0, 100, 100), rectangle(1, 130, 0, 100, 100)],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50)];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_findings_count(found) }, 1);
    let summary = unsafe { summary_of(found) };
    assert_eq!(summary.findings, 1);
    assert_eq!(summary.rules, 1);
    assert_eq!(summary.clean, 0);
    assert_eq!(summary.stopped, 0);
    assert_eq!(summary.fused, 0, "nothing crossed a region cut");

    let name = unsafe { rectilis_finding_rule(found, 0, &raw mut err) };
    assert!(!name.is_null(), "{}", unsafe { message(err) });
    assert_eq!(
        unsafe { CStr::from_ptr(name) }.to_str().unwrap(),
        "space 1/0:50"
    );
    unsafe { rectilis_string_free(name) };

    let mut area = 0u64;
    assert!(unsafe { rectilis_finding_area(found, 0, &raw mut area, &raw mut err) });
    assert_eq!(area, 30 * 100, "the channel between the two rectangles");

    let mut at = RectilisRect {
        x1: 0,
        y1: 0,
        x2: 0,
        y2: 0,
    };
    assert!(unsafe { rectilis_finding_bbox(found, 0, &raw mut at, &raw mut err) });
    assert_eq!((at.x1, at.y1, at.x2, at.y2), (100, 0, 130, 100));

    let mut rings = 0usize;
    assert!(unsafe {
        rectilis_finding_rings(
            found,
            0,
            Some(count_rings),
            (&raw mut rings).cast(),
            &raw mut err,
        )
    });
    assert_eq!(rings, 1, "one outline and no hole");

    unsafe {
        rectilis_findings_free(found);
        rectilis_index_close(handle);
    }
}

/// A clean file is a handle with nothing in it, not a null pointer: no violations is an answer.
#[test]
fn a_file_that_keeps_the_rule_is_an_empty_answer_and_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![rectangle(1, 0, 0, 100, 100), rectangle(1, 300, 0, 100, 100)],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50)];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_findings_count(found) }, 0);
    assert_eq!(unsafe { summary_of(found) }.clean, 1);
    unsafe {
        rectilis_findings_free(found);
        rectilis_index_close(handle);
    }
}

/// The width and the enclosure rules, which carry one and two layers respectively.
#[test]
fn a_width_and_an_enclosure_rule_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![
            // A bar 30 wide, which a width rule of 50 refuses.
            rectangle(1, 0, 0, 30, 500),
            // A square inside a smaller enclosing square, so the enclosure rule is broken.
            rectangle(2, 1000, 0, 100, 100),
            rectangle(3, 1010, 10, 80, 80),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [
        RectilisRule {
            kind: RectilisRuleKind::Width,
            layer: 1,
            datatype: 0,
            by_layer: 0,
            by_datatype: 0,
            units: 50,
        },
        RectilisRule {
            kind: RectilisRuleKind::Enclosure,
            layer: 2,
            datatype: 0,
            by_layer: 3,
            by_datatype: 0,
            units: 60,
        },
    ];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { summary_of(found) }.rules, 2);
    assert_eq!(unsafe { rectilis_findings_count(found) }, 2);
    let names: Vec<String> = (0..2)
        .map(|i| {
            let name = unsafe { rectilis_finding_rule(found, i, &raw mut err) };
            assert!(!name.is_null(), "{}", unsafe { message(err) });
            let text = unsafe { CStr::from_ptr(name) }
                .to_str()
                .unwrap()
                .to_string();
            unsafe { rectilis_string_free(name) };
            text
        })
        .collect();
    assert_eq!(names, ["width 1/0:50", "enclosure 2/0 in 3/0:60"]);
    unsafe {
        rectilis_findings_free(found);
        rectilis_index_close(handle);
    }
}

/// A limit bounds what the handle holds, and the summary says the answer is of what was reached.
#[test]
fn a_limit_stops_the_check_and_the_summary_says_the_answer_is_partial() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![
            rectangle(1, 0, 0, 100, 100),
            rectangle(1, 130, 0, 100, 100),
            rectangle(1, 260, 0, 100, 100),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50)];
    let mut check = |limit| unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            limit,
            &raw mut err,
        )
    };

    let whole = check(0);
    assert!(!whole.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_findings_count(whole) }, 2, "two channels");
    assert_eq!(unsafe { summary_of(whole) }.stopped, 0);

    let short = check(1);
    assert!(!short.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_findings_count(short) }, 1);
    assert_eq!(unsafe { summary_of(short) }.stopped, 1);
    // Still not clean: a limit bounds how much is held, never the verdict.
    assert_eq!(unsafe { summary_of(short) }.clean, 0);

    unsafe {
        rectilis_findings_free(whole);
        rectilis_findings_free(short);
        rectilis_index_close(handle);
    }
}

/// Cutting the area into regions is a bound on memory and never on the answer, across the
/// boundary as well as inside the engine.
#[test]
fn the_region_side_does_not_change_what_the_check_finds() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "a",
        vec![
            rectangle(1, 0, 0, 100, 1000),
            rectangle(1, 130, 0, 100, 1000),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50)];

    for side in [0u64, 60, 137, 500, 100_000] {
        let found = unsafe {
            rectilis_check(
                handle,
                0,
                rules.as_ptr(),
                rules.len(),
                ptr::null(),
                side,
                0,
                &raw mut err,
            )
        };
        assert!(!found.is_null(), "{}", unsafe { message(err) });
        assert_eq!(
            unsafe { rectilis_findings_count(found) },
            1,
            "one violation at a region side of {side}"
        );
        let mut area = 0u64;
        assert!(unsafe { rectilis_finding_area(found, 0, &raw mut area, &raw mut err) });
        assert_eq!(area, 30 * 1000, "the whole channel at a side of {side}");
        unsafe { rectilis_findings_free(found) };
    }
    unsafe { rectilis_index_close(handle) };
}

/// Every way of asking the impossible, each refused with a message rather than answered.
#[test]
fn a_check_refuses_what_it_cannot_answer_instead_of_reporting_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 100, 100)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();

    // No rules at all: a caller who asked nothing, not a layout that keeps everything.
    let rules: [RectilisRule; 0] = [];
    let none = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            0,
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };
    assert!(none.is_null());
    assert!(unsafe { message(err) }.contains("at least one"));
    // A null array with no count is no rules too, refused by the check and not read.
    let none =
        unsafe { rectilis_check(handle, 0, ptr::null(), 0, ptr::null(), 0, 0, &raw mut err) };
    assert!(none.is_null());
    let (code, exit, _) = unsafe { coded(err) };
    assert_eq!((code.as_str(), exit), ("invalid_argument", 1));

    // A rule nothing can break, which would report nothing for every layout there is.
    let tiny = [space(1, 0, 1)];
    let refused = unsafe {
        rectilis_check(
            handle,
            0,
            tiny.as_ptr(),
            tiny.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };
    assert!(refused.is_null());
    assert!(unsafe { message(err) }.contains("not touching"));

    // A null array with a count, which would be a read of nothing at all.
    let lying =
        unsafe { rectilis_check(handle, 0, ptr::null(), 1, ptr::null(), 0, 0, &raw mut err) };
    assert!(lying.is_null());
    assert!(unsafe { message(err) }.contains("null"));

    // A cell that is not there.
    let good = [space(1, 0, 50)];
    let absent = unsafe {
        rectilis_check(
            handle,
            999,
            good.as_ptr(),
            good.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };
    assert!(absent.is_null());
    assert!(!unsafe { message(err) }.is_empty());

    unsafe { rectilis_index_close(handle) };
}

/// Reaching past the last finding is an error and never a dereference, and a null handle answers
/// as every other null handle here does.
#[test]
fn a_finding_that_is_not_there_is_an_error_and_not_a_wrong_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "a", vec![rectangle(1, 0, 0, 100, 100)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50)];
    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };
    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_findings_count(found) }, 0);

    let mut area = 0u64;
    assert!(!unsafe { rectilis_finding_area(found, 0, &raw mut area, &raw mut err) });
    assert!(unsafe { message(err) }.contains("0"));
    assert!(unsafe { rectilis_finding_rule(found, 7, &raw mut err) }.is_null());
    assert!(!unsafe { message(err) }.is_empty());

    assert_eq!(unsafe { rectilis_findings_count(ptr::null()) }, 0);
    unsafe { rectilis_findings_free(ptr::null_mut()) };
    assert!(!unsafe { rectilis_finding_area(ptr::null(), 0, &raw mut area, &raw mut err) });
    assert!(unsafe { message(err) }.contains("null"));

    unsafe {
        rectilis_findings_free(found);
        rectilis_index_close(handle);
    }
}

/// An area rule through the ABI: the shape itself is the finding, and the merge is part of the rule.
#[test]
fn an_area_rule_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "areas",
        vec![
            rectangle(1, 0, 0, 10, 10),
            rectangle(1, 200, 0, 100, 100),
            // Abutting, so these two are one shape of 1,000 square units and keep the rule.
            rectangle(2, 0, 0, 10, 50),
            rectangle(2, 10, 0, 10, 50),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [area_rule(1, 0, 1_000), area_rule(2, 0, 600)];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(
        unsafe { rectilis_findings_count(found) },
        1,
        "the 10 by 10 shape only: the merged pair holds 1,000"
    );
    let name = unsafe { rectilis_finding_rule(found, 0, &raw mut err) };
    assert_eq!(
        unsafe { CStr::from_ptr(name) }.to_str().unwrap(),
        "area 1/0:1000"
    );
    unsafe { rectilis_string_free(name) };

    let mut covered = 0u64;
    assert!(unsafe { rectilis_finding_area(found, 0, &raw mut covered, &raw mut err) });
    assert_eq!(covered, 100, "the shape's own area, not a part of it");

    unsafe { rectilis_findings_free(found) };
    unsafe { rectilis_index_close(handle) };
}

/// An area rule answers over part of a cell: a shape reaching its own area past the box keeps it.
#[test]
fn an_area_rule_answers_over_part_of_a_cell() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "window",
        vec![rectangle(1, 0, 0, 10, 10), rectangle(1, 400, 400, 300, 300)],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [area_rule(1, 0, 20_000)];
    let part = RectilisRect {
        x1: 0,
        y1: 0,
        x2: 500,
        y2: 500,
    };

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            &raw const part,
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(
        unsafe { rectilis_findings_count(found) },
        1,
        "the small shape only; the large one keeps the rule"
    );
    let summary = unsafe { summary_of(found) };
    assert_eq!(summary.checked.x2, 500, "the box that was walked");

    unsafe { rectilis_findings_free(found) };
    unsafe { rectilis_index_close(handle) };
}

/// An enclosed-area rule through the ABI: the hole is the finding, not the frame around it.
#[test]
fn an_enclosed_area_rule_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    // A frame 100 by 100 with a 60 by 60 hole.
    let path = write_oas(
        dir.path(),
        "frame",
        vec![
            rectangle(1, 0, 0, 100, 20),
            rectangle(1, 0, 80, 100, 20),
            rectangle(1, 0, 20, 20, 60),
            rectangle(1, 80, 20, 20, 60),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [RectilisRule {
        kind: RectilisRuleKind::EnclosedArea,
        layer: 1,
        datatype: 0,
        by_layer: 0,
        by_datatype: 0,
        units: 4_000,
    }];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_findings_count(found) }, 1);
    let name = unsafe { rectilis_finding_rule(found, 0, &raw mut err) };
    assert_eq!(
        unsafe { CStr::from_ptr(name) }.to_str().unwrap(),
        "enclosed area 1/0:4000"
    );
    unsafe { rectilis_string_free(name) };

    let mut covered = 0u64;
    assert!(unsafe { rectilis_finding_area(found, 0, &raw mut covered, &raw mut err) });
    assert_eq!(covered, 60 * 60, "the void, not the frame");

    unsafe { rectilis_findings_free(found) };
    unsafe { rectilis_index_close(handle) };
}

fn perimeter_rule(layer: u64, datatype: u64, units: u64) -> RectilisRule {
    RectilisRule {
        kind: RectilisRuleKind::Perimeter,
        layer,
        datatype,
        by_layer: 0,
        by_datatype: 0,
        units,
    }
}

/// A perimeter rule through the ABI, with the boundary it was judged on readable beside the area.
#[test]
fn a_perimeter_rule_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "boundaries",
        vec![
            rectangle(1, 0, 0, 10, 10),
            rectangle(1, 200, 0, 100, 100),
            // Abutting, so these two are one shape whose boundary is 140 and keeps the rule.
            rectangle(2, 0, 0, 10, 50),
            rectangle(2, 10, 0, 10, 50),
        ],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [perimeter_rule(1, 0, 200), perimeter_rule(2, 0, 130)];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(!found.is_null(), "{}", unsafe { message(err) });
    assert_eq!(
        unsafe { rectilis_findings_count(found) },
        1,
        "the 10 by 10 shape only: the merged pair has a boundary of 140"
    );
    let name = unsafe { rectilis_finding_rule(found, 0, &raw mut err) };
    assert_eq!(
        unsafe { CStr::from_ptr(name) }.to_str().unwrap(),
        "perimeter 1/0:200"
    );
    unsafe { rectilis_string_free(name) };

    let mut boundary = 0u64;
    assert!(unsafe { rectilis_finding_perimeter(found, 0, &raw mut boundary, &raw mut err) });
    assert_eq!(boundary, 40, "the shape's own boundary");
    let mut covered = 0u64;
    assert!(unsafe { rectilis_finding_area(found, 0, &raw mut covered, &raw mut err) });
    assert_eq!(covered, 100, "the area comes with every finding too");

    unsafe { rectilis_findings_free(found) };
    unsafe { rectilis_index_close(handle) };
}

/// A perimeter rule under five units is refused through the ABI, with its own reason.
#[test]
fn a_perimeter_rule_under_five_units_is_refused_through_the_abi() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "any", vec![rectangle(1, 0, 0, 100, 100)]);
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [perimeter_rule(1, 0, 4)];

    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };

    assert!(found.is_null(), "a rule of four units should be refused");
    // `message` frees the error, so there is nothing left to free after this.
    let said = unsafe { message(err) };
    assert!(said.contains("boundary of four"), "{said}");
    unsafe { rectilis_index_close(handle) };
}

// ---------------------------------------------------------------------------------------
// What a file holds and what it calls it.
// ---------------------------------------------------------------------------------------

/// Writes a file with two top cells, each placing the same leaf, so the leaf is not one.
fn write_two_tops(dir: &Path, name: &str) -> CString {
    let placed = |at: Point| {
        Element::Placement(Placement {
            cell: NameRef::Name("SHARED".into()),
            at,
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        })
    };
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            Cell {
                name: "SHARED".into(),
                elements: vec![rectangle(1, 0, 0, 100, 100)],
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP_A".into(),
                elements: vec![rectangle(2, 0, 0, 100, 100), placed(Point::new(200, 0))],
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP_B".into(),
                elements: vec![rectangle(3, 0, 0, 50, 50), placed(Point::new(0, 200))],
                properties: vec![],
                name_properties: vec![],
            },
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    CString::new(path.to_str().unwrap()).unwrap()
}

unsafe extern "C" fn gather_cell(user: *mut c_void, cell: u32) -> bool {
    // SAFETY: the test passes a `&mut Vec<u32>` as `user`.
    let out = unsafe { &mut *(user as *mut Vec<u32>) };
    out.push(cell);
    true
}

unsafe extern "C" fn one_cell_only(user: *mut c_void, cell: u32) -> bool {
    // SAFETY: as above.
    let out = unsafe { &mut *(user as *mut Vec<u32>) };
    out.push(cell);
    false
}

#[test]
fn a_file_with_several_top_cells_can_be_asked_which_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_two_tops(dir.path(), "tops");
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();

    // Asking for *the* top cell of such a file fails, and has to: there is no one answer. What
    // the message may not do is send the caller somewhere they cannot go.
    let mut only = u32::MAX;
    assert!(!unsafe { rectilis_top_cell(handle, &raw mut only, &raw mut err) });
    let message = unsafe { CStr::from_ptr(rectilis_error_message(err)) }
        .to_string_lossy()
        .into_owned();
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();
    assert!(message.contains("2 top cells"), "{message}");
    assert!(
        message.contains("rectilis_top_cells"),
        "the message has to name the call that lists them, since a caller who has no name \
         cannot use rectilis_cell_by_name: {message}"
    );

    // And that call lists them. The leaf both of them place is not one, which is the whole
    // claim: a walk over every cell would hand back three.
    let mut got: Vec<u32> = Vec::new();
    assert!(unsafe {
        rectilis_top_cells(
            handle,
            Some(gather_cell),
            (&raw mut got).cast(),
            &raw mut err,
        )
    });
    assert!(err.is_null());
    assert_eq!(got.len(), 2, "two top cells, not every cell");

    let mut names: Vec<String> = got
        .iter()
        .map(|cell| {
            let name = unsafe { rectilis_cell_name(handle, *cell, &raw mut err) };
            assert!(!name.is_null());
            let owned = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            unsafe { rectilis_string_free(name) };
            owned
        })
        .collect();
    names.sort();
    assert_eq!(names, vec!["TOP_A".to_string(), "TOP_B".to_string()]);

    // Every id it hands back is one `rectilis_cell_bbox` takes, so the listing is usable and not
    // merely informative.
    for cell in &got {
        let mut box4 = RectilisRect {
            x1: 0,
            y1: 0,
            x2: 0,
            y2: 0,
        };
        assert!(unsafe { rectilis_cell_bbox(handle, *cell, &raw mut box4, &raw mut err) });
        assert!(box4.x2 > box4.x1);
    }

    // A callback that returns false stops the walk, as every other listing here promises.
    let mut one: Vec<u32> = Vec::new();
    assert!(unsafe {
        rectilis_top_cells(
            handle,
            Some(one_cell_only),
            (&raw mut one).cast(),
            &raw mut err,
        )
    });
    assert_eq!(one.len(), 1, "stopped after the first");

    // A file with one top cell lists that one, so a caller never needs both calls.
    let single = write_oas(dir.path(), "single", vec![rectangle(1, 0, 0, 100, 60)]);
    let plain = unsafe { open(&single) };
    let mut just_one: Vec<u32> = Vec::new();
    assert!(unsafe {
        rectilis_top_cells(
            plain,
            Some(gather_cell),
            (&raw mut just_one).cast(),
            &raw mut err,
        )
    });
    assert_eq!(just_one, vec![unsafe { top_of(plain) }]);
    unsafe { rectilis_index_close(plain) };

    // A null callback is an error rather than a walk that does nothing.
    assert!(!unsafe { rectilis_top_cells(handle, None, ptr::null_mut(), &raw mut err) });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };

    unsafe { rectilis_index_close(handle) };
}

unsafe extern "C" fn gather_layer(user: *mut c_void, layer: u64, datatype: u64) -> bool {
    // SAFETY: the test passes a `&mut Vec<(u64, u64)>` as `user`.
    let out = unsafe { &mut *(user as *mut Vec<(u64, u64)>) };
    out.push((layer, datatype));
    true
}

unsafe extern "C" fn one_layer_only(user: *mut c_void, layer: u64, datatype: u64) -> bool {
    // SAFETY: as above.
    let out = unsafe { &mut *(user as *mut Vec<(u64, u64)>) };
    out.push((layer, datatype));
    false
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn gather_name(
    user: *mut c_void,
    name: *const c_char,
    layer_lo: u64,
    layer_hi: u64,
    datatype_lo: u64,
    datatype_hi: u64,
    text: bool,
) -> bool {
    // SAFETY: the test passes a `&mut Vec<...>` as `user`, and `name` is live for the call.
    let out = unsafe { &mut *(user as *mut Vec<(String, u64, u64, u64, u64, bool)>) };
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    out.push((name, layer_lo, layer_hi, datatype_lo, datatype_hi, text));
    true
}

unsafe extern "C" fn gather_label(
    user: *mut c_void,
    layer: u64,
    datatype: u64,
    text: *const c_char,
    x: i64,
    y: i64,
) -> bool {
    // SAFETY: as above.
    let out = unsafe { &mut *(user as *mut Vec<(u64, u64, String, i64, i64)>) };
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    out.push((layer, datatype, text, x, y));
    true
}

/// The layers a file uses come back ascending, and a callback that says stop is obeyed.
#[test]
fn the_layers_a_file_uses_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "layers",
        vec![
            rect_on(2, 0, 0, 0, 100, 100),
            rect_on(1, 0, 200, 0, 100, 100),
            rect_on(1, 5, 400, 0, 100, 100),
        ],
    );
    let handle = unsafe { open(&path) };

    let mut got: Vec<(u64, u64)> = Vec::new();
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe {
        rectilis_layers(
            handle,
            Some(gather_layer),
            (&raw mut got).cast(),
            &raw mut err,
        )
    });
    assert!(err.is_null());
    assert_eq!(got, vec![(1, 0), (1, 5), (2, 0)], "ascending");

    // A callback that returns false stops the walk, which is what the type promises.
    let mut one: Vec<(u64, u64)> = Vec::new();
    assert!(unsafe {
        rectilis_layers(
            handle,
            Some(one_layer_only),
            (&raw mut one).cast(),
            &raw mut err,
        )
    });
    assert_eq!(one.len(), 1, "stopped after the first");

    unsafe { rectilis_index_close(handle) };
}

/// A file's layer names come back with their ranges and their geometry-or-text flag.
#[test]
fn the_names_a_file_gives_its_layers_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas_named(
        dir.path(),
        "named",
        vec![
            rectilis_oasis::LayerName {
                name: "met1".into(),
                text: false,
                layers: (1, 1),
                types: (0, 0),
            },
            rectilis_oasis::LayerName {
                name: "lbl".into(),
                text: true,
                layers: (5, 9),
                types: (0, 3),
            },
        ],
        vec![rectangle(1, 0, 0, 100, 100)],
    );
    let handle = unsafe { open(&path) };

    let mut got: Vec<(String, u64, u64, u64, u64, bool)> = Vec::new();
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe {
        rectilis_layer_names(
            handle,
            Some(gather_name),
            (&raw mut got).cast(),
            &raw mut err,
        )
    });
    assert!(err.is_null());
    assert_eq!(
        got,
        vec![
            ("met1".to_string(), 1, 1, 0, 0, false),
            ("lbl".to_string(), 5, 9, 0, 3, true),
        ]
    );

    // One lookup, and the text table is a different question from the geometry one.
    let mut name: *mut c_char = ptr::null_mut();
    assert!(unsafe { rectilis_layer_name(handle, 1, 0, false, &raw mut name, &raw mut err) });
    assert!(!name.is_null());
    assert_eq!(unsafe { CStr::from_ptr(name) }.to_str().unwrap(), "met1");
    unsafe { rectilis_string_free(name) };

    // A name the file does not give is null and true: an answer, not a failure.
    let mut none: *mut c_char = ptr::null_mut();
    assert!(unsafe { rectilis_layer_name(handle, 99, 0, false, &raw mut none, &raw mut err) });
    assert!(none.is_null());
    assert!(err.is_null());

    // The same key asked of the text table, which names nothing there.
    let mut as_text: *mut c_char = ptr::null_mut();
    assert!(unsafe { rectilis_layer_name(handle, 1, 0, true, &raw mut as_text, &raw mut err) });
    assert!(as_text.is_null(), "met1 names geometry, not text");

    unsafe { rectilis_index_close(handle) };
}

/// A file with no layer names calls nothing and still succeeds.
#[test]
fn a_file_that_names_no_layers_is_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "unnamed", vec![rectangle(1, 0, 0, 100, 100)]);
    let handle = unsafe { open(&path) };

    let mut got: Vec<(String, u64, u64, u64, u64, bool)> = Vec::new();
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe {
        rectilis_layer_names(
            handle,
            Some(gather_name),
            (&raw mut got).cast(),
            &raw mut err,
        )
    });
    assert!(err.is_null());
    assert!(got.is_empty());

    unsafe { rectilis_index_close(handle) };
}

/// A null callback is refused rather than ignored, for each of the two walks.
#[test]
fn a_null_callback_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(dir.path(), "null_cb", vec![rectangle(1, 0, 0, 100, 100)]);
    let handle = unsafe { open(&path) };

    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(!unsafe { rectilis_layers(handle, None, ptr::null_mut(), &raw mut err) });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };

    err = ptr::null_mut();
    assert!(!unsafe { rectilis_layer_names(handle, None, ptr::null_mut(), &raw mut err) });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };

    unsafe { rectilis_index_close(handle) };
}

/// Labels come back with their layer, their text and where they sit.
///
/// The engine could always read them and this surface had no way to ask, so a caller could read
/// the geometry of a net and not its name.
#[test]
fn the_labels_of_a_cell_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "labels",
        vec![
            rectangle(1, 0, 0, 100, 100),
            Element::Text(rectilis_oasis::Text {
                string: NameRef::Name("VDD".into()),
                layer: 7,
                texttype: 2,
                at: Point::new(40, 50),
                repetition: None,
                properties: vec![],
            }),
        ],
    );
    let handle = unsafe { open(&path) };

    let mut got: Vec<(u64, u64, String, i64, i64)> = Vec::new();
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe {
        rectilis_labels(
            handle,
            top_of(handle),
            ptr::null(),
            Some(gather_label),
            (&raw mut got).cast(),
            &raw mut err,
        )
    });
    assert!(err.is_null());
    assert_eq!(got, vec![(7, 2, "VDD".to_string(), 40, 50)]);

    // A box the label is not in holds no labels, which is what bounding the read means.
    let mut none: Vec<(u64, u64, String, i64, i64)> = Vec::new();
    let far = RectilisRect {
        x1: 10_000,
        y1: 10_000,
        x2: 20_000,
        y2: 20_000,
    };
    assert!(unsafe {
        rectilis_labels(
            handle,
            top_of(handle),
            &raw const far,
            Some(gather_label),
            (&raw mut none).cast(),
            &raw mut err,
        )
    });
    assert!(none.is_empty());

    unsafe { rectilis_index_close(handle) };
}

/// A comparison can be asked about some layers, and the rest are never read.
#[test]
fn a_comparison_can_name_its_layers() {
    let dir = tempfile::tempdir().unwrap();
    let before = write_oas(
        dir.path(),
        "layers_before",
        vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 0, 0, 100, 100)],
    );
    // Only layer 2 moved.
    let after = write_oas(
        dir.path(),
        "layers_after",
        vec![rectangle(1, 0, 0, 100, 100), rect_on(2, 0, 50, 0, 100, 100)],
    );
    let first = unsafe { open(&before) };
    let second = unsafe { open(&after) };

    // Layer 1 alone is clean, because layer 2 is never read.
    let keys: [u64; 2] = [1, 0];
    let options = RectilisDiffOptions {
        region_side: 0,
        sliver: 0,
        no_skip_identical: 0,
        no_skip_shared: 0,
        layers: keys.as_ptr(),
        layer_count: 1,
    };
    let mut summary = RectilisDiffSummary {
        area: 0,
        layers: 0,
        regions_compared: 0,
        regions_skipped: 0,
        complete: 0,
        skipped_identical: 0,
        rounded_cells: 0,
    };
    let mut err: *mut RectilisError = ptr::null_mut();
    assert!(unsafe {
        rectilis_diff(
            first,
            top_of(first),
            second,
            top_of(second),
            ptr::null(),
            &raw const options,
            None,
            ptr::null_mut(),
            &raw mut summary,
            &raw mut err,
        )
    });
    assert!(err.is_null());
    assert_eq!(summary.area, 0, "layer 1 is the same in both");

    // A list with a pointer and no pairs is refused: it would compare nothing and read clean,
    // and "no layers" is what a caller most easily writes when meaning "every layer".
    let empty = RectilisDiffOptions {
        region_side: 0,
        sliver: 0,
        no_skip_identical: 0,
        no_skip_shared: 0,
        layers: keys.as_ptr(),
        layer_count: 0,
    };
    err = ptr::null_mut();
    assert!(!unsafe {
        rectilis_diff(
            first,
            top_of(first),
            second,
            top_of(second),
            ptr::null(),
            &raw const empty,
            None,
            ptr::null_mut(),
            &raw mut summary,
            &raw mut err,
        )
    });
    assert!(!err.is_null());
    assert_eq!(
        unsafe { CStr::from_ptr(rectilis_error_code(err)) }.to_str(),
        Ok("invalid_argument")
    );
    unsafe { rectilis_error_free(err) };

    unsafe { rectilis_index_close(second) };
    unsafe { rectilis_index_close(first) };
}

/// A file whose three figures are three different numbers: a leaf holding one record that a
/// repetition copies four times, placed three times by a top cell that holds one record of its
/// own. So 1 stored, 4 once the repetition is counted, and 12 once the placements are - a fixture
/// where answering any of the three questions with another's number is visible.
fn write_repeated(dir: &Path, name: &str) -> CString {
    let placed = |at: Point| {
        Element::Placement(Placement {
            cell: NameRef::Name("LEAF".into()),
            at,
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        })
    };
    let repeated = Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(0, 0),
        width: 100,
        height: 100,
        repetition: Some(Repetition::Line {
            count: 4,
            step: Point::new(200, 0),
        }),
        properties: vec![],
    });
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            Cell {
                name: "LEAF".into(),
                elements: vec![repeated],
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP".into(),
                elements: vec![
                    rect_on(2, 0, 0, 0, 50, 50),
                    placed(Point::new(0, 1000)),
                    placed(Point::new(0, 2000)),
                    placed(Point::new(0, 3000)),
                ],
                properties: vec![],
                name_properties: vec![],
            },
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    CString::new(path.to_str().unwrap()).unwrap()
}

/// `(layer, datatype, text, records, expanded)` for each entry the walk hands over.
type Counts = Vec<(u64, u64, bool, u64, u64)>;

unsafe extern "C" fn gather_count(
    user: *mut c_void,
    layer: u64,
    datatype: u64,
    text: bool,
    records: u64,
    expanded: u64,
) -> bool {
    // SAFETY: the test passes a `&mut Counts` as `user`.
    let out = unsafe { &mut *(user as *mut Counts) };
    out.push((layer, datatype, text, records, expanded));
    true
}

unsafe extern "C" fn gather_row(
    user: *mut c_void,
    _cell: u32,
    name: *const c_char,
    _area: f64,
    placements: u64,
    shapes: u64,
) -> bool {
    // SAFETY: the test passes a `&mut Vec<(String, u64, u64)>` as `user`, and `name` is live for
    // the call.
    let out = unsafe { &mut *(user as *mut Vec<(String, u64, u64)>) };
    let name = unsafe { CStr::from_ptr(name) }
        .to_str()
        .unwrap()
        .to_string();
    out.push((name, placements, shapes));
    true
}

unsafe extern "C" fn gather_total(
    user: *mut c_void,
    layer: u64,
    datatype: u64,
    text: bool,
    expanded: u64,
) -> bool {
    // SAFETY: the test passes a `&mut Vec<(u64, u64, bool, u64)>` as `user`.
    let out = unsafe { &mut *(user as *mut Vec<(u64, u64, bool, u64)>) };
    out.push((layer, datatype, text, expanded));
    true
}

#[test]
fn how_much_a_cell_holds_is_answered_from_the_index_and_not_by_reading_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_repeated(dir.path(), "repeated");
    let mut err: *mut RectilisError = ptr::null_mut();
    let index = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), 0, &raw mut err) };
    assert!(!index.is_null());

    // The walk, which is what makes the counts askable: before it only the top cells had ids a
    // caller could get, and the leaf holding all the geometry here is not a top cell.
    let mut cells: Vec<u32> = Vec::new();
    assert!(unsafe {
        rectilis_cells(
            index,
            Some(gather_cell),
            (&raw mut cells).cast(),
            &raw mut err,
        )
    });
    assert_eq!(cells.len(), 2, "every cell, not only the top one");
    let mut names: Vec<String> = Vec::new();
    for &cell in &cells {
        let name = unsafe { rectilis_cell_name(index, cell, &raw mut err) };
        assert!(!name.is_null());
        names.push(
            unsafe { CStr::from_ptr(name) }
                .to_str()
                .unwrap()
                .to_string(),
        );
        unsafe { rectilis_string_free(name) };
    }
    names.sort();
    assert_eq!(names, vec!["LEAF".to_string(), "TOP".to_string()]);

    let mut leaf = 0u32;
    assert!(unsafe { rectilis_cell_by_name(index, c"LEAF".as_ptr(), &raw mut leaf, &raw mut err) });
    let mut top = 0u32;
    assert!(unsafe { rectilis_cell_by_name(index, c"TOP".as_ptr(), &raw mut top, &raw mut err) });

    // What the leaf's own definition holds: one record, four once the repetition inside it is
    // counted. Two numbers that are equal in most files and not in this one.
    let mut leaf_counts: Counts = Vec::new();
    assert!(unsafe {
        rectilis_cell_layer_counts(
            index,
            leaf,
            Some(gather_count),
            (&raw mut leaf_counts).cast(),
            &raw mut err,
        )
    });
    assert_eq!(leaf_counts, vec![(1, 0, false, 1, 4)]);

    // The top cell stores one rectangle of its own and nothing of the leaf's, however often it
    // places it.
    let mut top_counts: Counts = Vec::new();
    assert!(unsafe {
        rectilis_cell_layer_counts(
            index,
            top,
            Some(gather_count),
            (&raw mut top_counts).cast(),
            &raw mut err,
        )
    });
    assert_eq!(top_counts, vec![(2, 0, false, 1, 1)]);

    // And what the hierarchy holds: the leaf's four, three times over, plus the top's own one.
    let mut totals: Vec<(u64, u64, bool, u64)> = Vec::new();
    assert!(unsafe {
        rectilis_cell_layer_totals(
            index,
            top,
            Some(gather_total),
            (&raw mut totals).cast(),
            &raw mut err,
        )
    });
    totals.sort();
    assert_eq!(
        totals,
        vec![(1, 0, false, 12), (2, 0, false, 1)],
        "twelve, not the four the leaf stores nor the one record it is held as"
    );

    // The cell list: the leaf placed three times holding four shapes of its own, the top once
    // holding one, sorted by placements; and an order that is none is refused.
    let mut rows: Vec<(String, u64, u64)> = Vec::new();
    assert!(unsafe {
        rectilis_cell_rows(
            index,
            top,
            RECTILIS_CELL_ORDER_PLACEMENTS,
            Some(gather_row),
            (&raw mut rows).cast(),
            &raw mut err,
        )
    });
    assert_eq!(rows, vec![("LEAF".into(), 3, 4), ("TOP".into(), 1, 1)]);
    assert!(!unsafe {
        rectilis_cell_rows(
            index,
            top,
            9,
            Some(gather_row),
            (&raw mut rows).cast(),
            &raw mut err,
        )
    });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();

    // A cell the index does not have is a mistake and not an empty hierarchy.
    let mut nothing: Vec<(u64, u64, bool, u64)> = Vec::new();
    assert!(!unsafe {
        rectilis_cell_layer_totals(
            index,
            9999,
            Some(gather_total),
            (&raw mut nothing).cast(),
            &raw mut err,
        )
    });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();

    // A null callback is an error on all three, not a silent walk over nothing. One at a time,
    // because a list of the three calls would run them all before the first error is read and
    // leak two of them.
    assert!(!unsafe { rectilis_cells(index, None, ptr::null_mut(), &raw mut err) });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();
    assert!(!unsafe {
        rectilis_cell_layer_counts(index, leaf, None, ptr::null_mut(), &raw mut err)
    });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();
    assert!(!unsafe {
        rectilis_cell_layer_totals(index, top, None, ptr::null_mut(), &raw mut err)
    });
    assert!(!err.is_null());
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();

    // Returning false stops the walk where it is.
    let mut one: Vec<u32> = Vec::new();
    assert!(unsafe {
        rectilis_cells(
            index,
            Some(one_cell_only),
            (&raw mut one).cast(),
            &raw mut err,
        )
    });
    assert_eq!(one.len(), 1, "false stops it after the first cell");

    unsafe { rectilis_index_close(index) };
}

/// Three levels and a cell nobody defines. Each of the five figures the index stores about a cell
/// takes a different value here: the leaf holds a shape and places nothing, the middle cell holds a
/// text and places the leaf twice, the top holds two shapes and places the middle twice and the
/// ghost once, and the ghost holds nothing at all. So a call that reports one figure in place of
/// another is visible rather than coincidentally right.
fn write_layered(dir: &Path, name: &str) -> CString {
    let places = |cell: &str, at: Point| {
        Element::Placement(Placement {
            cell: NameRef::Name(cell.into()),
            at,
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        })
    };
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![
            Cell {
                name: "LEAF".into(),
                // One record that a repetition copies three times, so the record count and the
                // expanded count differ and a call that reported the second as the first shows.
                elements: vec![Element::Rectangle(Rectangle {
                    layer: 1,
                    datatype: 0,
                    at: Point::new(0, 0),
                    width: 100,
                    height: 100,
                    repetition: Some(Repetition::Line {
                        count: 3,
                        step: Point::new(200, 0),
                    }),
                    properties: vec![],
                })],
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "MID".into(),
                elements: vec![
                    Element::Text(Text {
                        string: NameRef::Name("here".into()),
                        layer: 3,
                        texttype: 0,
                        at: Point::new(10, 10),
                        repetition: None,
                        properties: vec![],
                    }),
                    places("LEAF", Point::new(0, 0)),
                    places("LEAF", Point::new(0, 500)),
                ],
                properties: vec![],
                name_properties: vec![],
            },
            Cell {
                name: "TOP".into(),
                elements: vec![
                    rect_on(2, 0, 0, 0, 50, 50),
                    rect_on(2, 0, 100, 0, 50, 50),
                    places("MID", Point::new(0, 1000)),
                    places("MID", Point::new(0, 2000)),
                    places("NOWHERE", Point::new(0, 3000)),
                ],
                properties: vec![],
                name_properties: vec![],
            },
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    CString::new(path.to_str().unwrap()).unwrap()
}

/// What `rectilis_cell_info` writes, as a tuple, so a whole row can be compared in one assertion.
fn figures(index: *const RectilisIndex, cell: u32) -> (u64, u64, u64, u32, bool) {
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut out = RectilisCellFigures {
        shape_records: 0,
        text_records: 0,
        instance_count: 0,
        depth_below: 0,
        ghost: false,
    };
    assert!(unsafe { rectilis_cell_info(index, cell, &raw mut out, &raw mut err) });
    assert!(err.is_null());
    (
        out.shape_records,
        out.text_records,
        out.instance_count,
        out.depth_below,
        out.ghost,
    )
}

#[test]
fn a_cells_own_figures_are_the_ones_the_command_line_reported_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_layered(dir.path(), "layered");
    let mut err: *mut RectilisError = ptr::null_mut();
    let index = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), 0, &raw mut err) };
    assert!(!index.is_null());

    let id = |name: &CStr| {
        let mut out = 0u32;
        let mut e: *mut RectilisError = ptr::null_mut();
        assert!(unsafe { rectilis_cell_by_name(index, name.as_ptr(), &raw mut out, &raw mut e) });
        out
    };
    let (leaf, mid, top, ghost) = (id(c"LEAF"), id(c"MID"), id(c"TOP"), id(c"NOWHERE"));

    // Five figures, and every one of them a different number from cell to cell. The leaf's one
    // record is one however many times the repetition inside it copies the shape.
    assert_eq!(figures(index, leaf), (1, 0, 0, 0, false));
    assert_eq!(figures(index, mid), (0, 1, 2, 1, false));
    assert_eq!(figures(index, top), (2, 0, 3, 2, false));
    assert_eq!(
        figures(index, ghost),
        (0, 0, 0, 0, true),
        "a cell that is placed and never defined holds nothing, and says so"
    );

    // The file-wide figures `rectilis stats` reports are these summed over the walk, which is how
    // the command itself arrives at them - so a caller needs no separate call for them.
    let mut cells: Vec<u32> = Vec::new();
    assert!(unsafe {
        rectilis_cells(
            index,
            Some(gather_cell),
            (&raw mut cells).cast(),
            &raw mut err,
        )
    });
    assert_eq!(cells.len(), 4, "the ghost is a cell of the file as well");
    let rows: Vec<_> = cells.iter().map(|&c| figures(index, c)).collect();
    assert_eq!(
        rows.iter().map(|r| r.2).sum::<u64>(),
        5,
        "two placements of the middle cell, two of the leaf and one of the ghost"
    );
    assert_eq!(rows.iter().filter(|r| r.4).count(), 1);

    // A cell the index does not have is a mistake, and the output is left alone rather than
    // half-written - the rule `rectilis_cell_bbox` and the rest of the ABI keep.
    let mut out = RectilisCellFigures {
        shape_records: 7,
        text_records: 7,
        instance_count: 7,
        depth_below: 7,
        ghost: true,
    };
    assert!(!unsafe { rectilis_cell_info(index, 9999, &raw mut out, &raw mut err) });
    assert!(
        !err.is_null(),
        "an unknown cell is a mistake with a message, not the plain false that means no box"
    );
    unsafe { rectilis_error_free(err) };
    err = ptr::null_mut();
    assert_eq!(
        out.shape_records, 7,
        "the out parameter is untouched on failure"
    );
    assert_eq!(out.depth_below, 7);

    // A null output is an error, not a write through null.
    assert!(!unsafe { rectilis_cell_info(index, top, ptr::null_mut(), &raw mut err) });
    assert!(!err.is_null(), "a null output is refused with a message");
    unsafe { rectilis_error_free(err) };

    unsafe { rectilis_index_close(index) };
}

/// Seven bands of a design, far enough apart in y that no gap of one reaches another, each
/// holding one thing a comparison has to be able to say. `moved` is the later run.
///
/// Band 0 the edit fixes, band 1 it leaves alone, band 2 it narrows and leaves broken, band 3 it
/// breaks, band 4 it bridges in the middle - one violation becoming two, which is the case a row
/// join cannot report at all and the reason a place is a group rather than a pair - and band 5 it
/// shifts far enough that the violation no longer touches where it was, which is one place or two
/// depending on the tolerance. Band 6 is on another layer under a rule of its own and is left
/// alone, so a place carries the rule it is of rather than the first rule compared.
fn two_runs(dir: &Path, name: &str, moved: bool) -> CString {
    let band = |n: i64| n * 1000;
    let mut shapes = vec![
        // Band 0: the gap is widened past the rule, so the violation goes.
        rectangle(1, 0, band(0), 100, 100),
        rectangle(1, if moved { 200 } else { 130 }, band(0), 100, 100),
        // Band 1: untouched by the edit.
        rectangle(1, 0, band(1), 100, 100),
        rectangle(1, 130, band(1), 100, 100),
        // Band 2: the gap narrows from 30 to 20, so the place is still broken and has moved.
        rectangle(1, 0, band(2), 100, 100),
        rectangle(1, if moved { 120 } else { 130 }, band(2), 100, 100),
        // Band 3: nothing to break the rule against until the edit adds it.
        rectangle(1, 0, band(3), 100, 100),
        // Band 4: a gap of 30 in both runs, bridged in the middle by the edit.
        rectangle(1, 0, band(4), 100, 100),
        rectangle(1, 130, band(4), 100, 100),
        // Band 5: the same pair, shifted 300 to the right, so the gap is nowhere near where it
        // was and only a tolerance can call the two the same place.
        rectangle(1, if moved { 300 } else { 0 }, band(5), 100, 100),
        rectangle(1, if moved { 430 } else { 130 }, band(5), 100, 100),
        // Band 6: a layer with a rule of its own, which the edit does not touch.
        rectangle(2, 0, band(6), 100, 100),
        rectangle(2, 120, band(6), 100, 100),
    ];
    if moved {
        shapes.push(rectangle(1, 130, band(3), 100, 100));
        // The bridge across band 4's channel, touching both sides, which cuts the one gap in two.
        shapes.push(rectangle(1, 100, band(4) + 40, 30, 20));
    }
    write_oas(dir, name, shapes)
}

/// Checks one run of the design against both rules and hands back the findings, which the caller
/// frees.
unsafe fn run_of(path: &CString) -> (*mut RectilisIndex, *mut rectilis::RectilisFindings) {
    // SAFETY: a path this test wrote.
    let handle = unsafe { open(path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50), space(2, 0, 40)];
    // SAFETY: the handle is live and the rules outlive the call.
    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            0,
            &raw mut err,
        )
    };
    assert!(!found.is_null(), "{}", unsafe { message(err) });
    (handle, found)
}

/// One place of a comparison as a row: what became of it, and how many findings each run put
/// there.
unsafe fn place(handle: *const RectilisPlaces, i: usize) -> (RectilisChange, usize, usize) {
    let mut err: *mut RectilisError = ptr::null_mut();
    let mut out = RectilisPlace {
        change: RectilisChange::Unchanged,
        before: 99,
        after: 99,
    };
    assert!(
        unsafe { rectilis_place_info(handle, i, &raw mut out, &raw mut err) },
        "{}",
        unsafe { message(err) }
    );
    (out.change, out.before, out.after)
}

/// The rule one place is of.
unsafe fn place_rule(handle: *const RectilisPlaces, i: usize) -> String {
    let mut err: *mut RectilisError = ptr::null_mut();
    let name = unsafe { rectilis_place_rule(handle, i, &raw mut err) };
    assert!(!name.is_null(), "{}", unsafe { message(err) });
    // SAFETY: a string this library just handed back, freed below.
    let said = unsafe { CStr::from_ptr(name) }
        .to_str()
        .unwrap()
        .to_string();
    unsafe { rectilis_string_free(name) };
    said
}

/// Every place of a comparison, as the row and the rule.
unsafe fn places_of(handle: *const RectilisPlaces) -> Vec<(String, RectilisChange, usize, usize)> {
    (0..unsafe { rectilis_places_count(handle) })
        .map(|i| {
            let (change, before, after) = unsafe { place(handle, i) };
            (unsafe { place_rule(handle, i) }, change, before, after)
        })
        .collect()
}

/// What an edit did to a design, from two runs held in memory and no findings file between them.
///
/// `rectilis compare` on the command line answers this from two files that `check --findings` wrote;
/// until now a caller holding both runs had to write them out and run the command to get the same
/// answer, which is the one thing the comparison did that no library call could.
#[test]
fn two_runs_of_the_checks_are_compared_without_a_file_between_them() {
    let dir = tempfile::tempdir().unwrap();
    let earlier = two_runs(dir.path(), "before", false);
    let later = two_runs(dir.path(), "after", true);
    let (first, before) = unsafe { run_of(&earlier) };
    let (second, after) = unsafe { run_of(&later) };
    let mut err: *mut RectilisError = ptr::null_mut();

    // Six violations before the edit and seven after it, which on their own say nothing about
    // what the edit did: the counts are nearly the same and the numbers name nothing.
    assert_eq!(unsafe { rectilis_findings_count(before) }, 6);
    assert_eq!(unsafe { rectilis_findings_count(after) }, 7);

    let places = unsafe { rectilis_findings_compare(before, after, 0, &raw mut err) };
    assert!(!places.is_null(), "{}", unsafe { message(err) });
    let rows = unsafe { places_of(places) };
    assert_eq!(
        rows.len(),
        8,
        "seven bands, and the one that moved too far to match is two places: {rows:?}"
    );

    let narrow = "space 1/0:50".to_string();
    let wide = "space 2/0:40".to_string();
    let of = |change: RectilisChange| {
        rows.iter()
            .filter(|row| row.1 == change)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        of(RectilisChange::Fixed),
        vec![
            (narrow.clone(), RectilisChange::Fixed, 1, 0),
            (narrow.clone(), RectilisChange::Fixed, 1, 0)
        ],
        "the band whose gap was widened, and where the gap that moved used to be"
    );
    assert_eq!(
        of(RectilisChange::New),
        vec![
            (narrow.clone(), RectilisChange::New, 0, 1),
            (narrow.clone(), RectilisChange::New, 0, 1)
        ],
        "the band the edit broke and where the gap that moved went; new is the only kind that \
         fails a gate"
    );
    assert_eq!(
        of(RectilisChange::Unchanged),
        vec![
            (narrow.clone(), RectilisChange::Unchanged, 1, 1),
            (wide.clone(), RectilisChange::Unchanged, 1, 1)
        ],
        "the band nothing touched and the other layer's, each under the rule it is of: a place \
         carries its own rule and not the first one compared"
    );
    assert_eq!(
        of(RectilisChange::Changed),
        vec![
            (narrow.clone(), RectilisChange::Changed, 1, 1),
            (narrow.clone(), RectilisChange::Changed, 1, 2)
        ],
        "the narrowed band, and the bridged one where one violation became two - a place is a \
         group and not a pair, so the second is one place rather than one fixed and two new"
    );

    // The tolerance covers a design whose geometry shifted, and is the only thing that can call
    // the far-moved gap one place. It decides what matches and never what counts as unchanged:
    // the place it joins is `changed`, because the geometry is not the same.
    let loose = unsafe { rectilis_findings_compare(before, after, 350, &raw mut err) };
    assert!(!loose.is_null(), "{}", unsafe { message(err) });
    let joined = unsafe { places_of(loose) };
    assert_eq!(
        joined.len(),
        7,
        "the fixed and the new of the band that moved are one place now: {joined:?}"
    );
    assert_eq!(
        joined
            .iter()
            .filter(|row| row.1 == RectilisChange::Changed)
            .count(),
        3,
        "and the one it joined is changed rather than unchanged"
    );
    assert!(
        !joined
            .iter()
            .any(|row| row.1 == RectilisChange::Fixed && row.3 == 0 && row.2 == 1 && row.0 == wide),
        "the other layer's place is not drawn into anything by the tolerance"
    );
    unsafe { rectilis_places_free(loose) };

    // The findings themselves, by their position in the two handles that were compared: the
    // split place names one finding of the earlier run and two of the later one, and a side with
    // nothing in it has nothing to name.
    let split = rows.iter().position(|row| row.3 == 2).unwrap();
    let mut at = 99usize;
    assert!(unsafe { rectilis_place_before(places, split, 0, &raw mut at, &raw mut err) });
    assert!(at < 6, "a position in the earlier run, which found six");
    let mut both = Vec::new();
    for k in 0..2 {
        assert!(unsafe { rectilis_place_after(places, split, k, &raw mut at, &raw mut err) });
        both.push(at);
    }
    assert!(both[0] < both[1], "the positions ascend: {both:?}");
    assert!(
        both[1] < 7,
        "a position in the later run, which found seven"
    );

    let introduced = rows
        .iter()
        .position(|row| row.1 == RectilisChange::New)
        .unwrap();
    assert!(!unsafe { rectilis_place_before(places, introduced, 0, &raw mut at, &raw mut err) });
    assert!(
        !err.is_null(),
        "a place the edit introduced has no earlier finding to name, and says so"
    );
    let fixed = rows
        .iter()
        .position(|row| row.1 == RectilisChange::Fixed)
        .unwrap();
    assert!(!unsafe { rectilis_place_after(places, fixed, 0, &raw mut at, &raw mut err) });
    assert!(
        !err.is_null(),
        "and a place the edit fixed has no later one: the two sides are not the same list"
    );

    // A run compared with itself is every place unchanged, whatever the edit did elsewhere.
    let same = unsafe { rectilis_findings_compare(after, after, 0, &raw mut err) };
    assert!(!same.is_null(), "{}", unsafe { message(err) });
    assert_eq!(unsafe { rectilis_places_count(same) }, 7);
    for (i, row) in unsafe { places_of(same) }.iter().enumerate() {
        assert_eq!(row.1, RectilisChange::Unchanged, "place {i} against itself");
    }
    unsafe { rectilis_places_free(same) };

    // The failures, each with a reason in words rather than a bare false.
    let refused = unsafe { rectilis_findings_compare(ptr::null(), after, 0, &raw mut err) };
    assert!(refused.is_null());
    assert!(
        !err.is_null(),
        "a run that is not there is a mistake with a message, not an empty comparison"
    );
    let mut out = RectilisPlace {
        change: RectilisChange::Changed,
        before: 7,
        after: 7,
    };
    assert!(!unsafe { rectilis_place_info(places, 99, &raw mut out, &raw mut err) });
    assert!(
        !err.is_null(),
        "a place that does not exist says how many there are"
    );
    assert_eq!(out.before, 7, "the out parameter is untouched on failure");
    assert!(!unsafe { rectilis_place_info(places, 0, ptr::null_mut(), &raw mut err) });
    assert!(!err.is_null(), "a null output is refused with a message");
    assert!(!unsafe { rectilis_place_before(places, split, 9, &raw mut at, &raw mut err) });
    assert!(
        !err.is_null(),
        "asking for a finding a side does not hold says how many it reported"
    );

    unsafe {
        rectilis_places_free(places);
        rectilis_findings_free(before);
        rectilis_findings_free(after);
        rectilis_index_close(first);
        rectilis_index_close(second);
    }
}

/// A limit reaches C as numbers, with a flag beside each number the engine may not know: here the
/// cell tables of 100,000 empty cells, which the least budget, 64 MiB, cannot hold, and the budget
/// that would.
#[test]
fn a_limit_says_which_of_its_numbers_are_known() {
    let dir = tempfile::tempdir().unwrap();
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: (0..100_000)
            .map(|i| Cell {
                name: format!("C{i:06}"),
                elements: vec![],
                properties: vec![],
                name_properties: vec![],
            })
            .collect(),
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.path().join("many.oas");
    fs::write(&path, &bytes).unwrap();
    let path = CString::new(path.to_str().unwrap()).unwrap();
    let mut err: *mut RectilisError = ptr::null_mut();
    let opened = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), 64 << 20, &raw mut err) };
    assert!(opened.is_null(), "100,000 cells fitted in 64 MiB");
    let code = unsafe { CStr::from_ptr(rectilis_error_code(err)) };
    assert_eq!(code.to_str().unwrap(), "tables_over_budget");
    let mut hit = RectilisLimit {
        name: ptr::null(),
        limit: 0,
        need: 0,
        has_need: false,
        need_at_least: true,
        suggested: 0,
        has_suggested: false,
    };
    assert!(unsafe { rectilis_error_limit(err, &raw mut hit) });
    let name = unsafe { CStr::from_ptr(hit.name) };
    assert_eq!(name.to_str().unwrap(), "table_bytes");
    // The load stopped at the limit, so the need it knows is the limit, and it is a floor.
    assert!(hit.has_need && hit.need_at_least && hit.need >= hit.limit);
    assert!(hit.has_suggested && hit.suggested > 64 << 20);
    unsafe { rectilis_error_free(err) };
}

/// A view and a go-to keep the boundary's rules: a null refused by its code, an out parameter
/// untouched on failure, a list refused as a view, and none told apart from a failure.
#[test]
fn views_and_go_to_keep_the_rules_of_the_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "v",
        vec![
            rectangle(1, 0, 0, 1000, 1000),
            Element::Text(Text {
                layer: 5,
                texttype: 0,
                string: NameRef::Name("VDD".into()),
                at: Point::new(10, 20),
                repetition: None,
                properties: vec![],
            }),
        ],
    );
    unsafe {
        let index = open(&path);
        let mut err: *mut RectilisError = ptr::null_mut();
        let untouched = RectilisRect {
            x1: 7,
            y1: 7,
            x2: 7,
            y2: 7,
        };
        let mut out = untouched;
        assert!(!rectilis_view_window(
            ptr::null(),
            &raw mut out,
            &raw mut err
        ));
        assert_eq!(coded(err).0, "null_argument");
        assert_eq!((out.x1, out.y2), (untouched.x1, untouched.y2));
        err = ptr::null_mut();

        let whole = RectilisRect {
            x1: 0,
            y1: 0,
            x2: 1000,
            y2: 1000,
        };
        let view: *mut RectilisView =
            rectilis_view_of(index, ptr::null(), whole, false, &raw mut err);
        assert!(!view.is_null() && err.is_null());
        assert!(rectilis_view_cell(view, &raw mut err).is_null());
        assert!(err.is_null(), "a view that names no cell is not a failure");
        let line = RectilisRect {
            x1: 0,
            y1: 0,
            x2: 10,
            y2: 0,
        };
        assert!(rectilis_view_of(index, ptr::null(), line, false, &raw mut err).is_null());
        assert_eq!(coded(err).0, "invalid_argument");
        err = ptr::null_mut();

        let list = rectilis_view_list_new(&raw mut err);
        assert!(rectilis_view_list_append(
            list,
            c"one".as_ptr(),
            ptr::null(),
            view,
            &raw mut err
        ));
        let text = rectilis_view_list_to_json(list, &raw mut err);
        assert!(rectilis_view_from_json(text, &raw mut err).is_null());
        assert_eq!(coded(err).0, "invalid_input");
        err = ptr::null_mut();
        rectilis_string_free(text);
        rectilis_view_list_free(list);
        rectilis_view_free(view);

        let found = rectilis_locate(index, ptr::null(), c"VDD".as_ptr(), &raw mut err);
        assert!(!found.is_null() && err.is_null());
        assert_eq!(rectilis_located_count(found), 1);
        let mut place = std::mem::MaybeUninit::<RectilisFound>::zeroed().assume_init();
        assert!(rectilis_located_at(found, 0, &raw mut place, &raw mut err));
        assert_eq!(place.kind, RectilisFoundKind::Text);
        assert_eq!((place.layer, place.place.x1, place.place.y1), (5, 10, 20));
        let name = rectilis_located_name(found, 0, &raw mut err);
        assert_eq!(CStr::from_ptr(name).to_str().unwrap(), "VDD");
        rectilis_string_free(name);
        assert!(!rectilis_located_at(found, 1, &raw mut place, &raw mut err));
        assert_eq!(coded(err).0, "invalid_argument");
        assert_eq!(
            place.kind,
            RectilisFoundKind::Text,
            "the output was written on failure"
        );
        rectilis_located_free(found);
        rectilis_index_close(index);
    }
}

/// A polygon list from C is held to the memory budget its handle was opened with, as the command
/// line's flat queries are to `--memory-budget`: one comb of three million vertices decodes to
/// more than half of 64 MiB, so it is refused there, and drawn at the default budget.
#[test]
fn a_query_is_held_to_the_memory_budget_of_its_handle() {
    unsafe extern "C" fn count(
        user: *mut c_void,
        _layer: u64,
        _datatype: u64,
        _xy: *const i64,
        _points: usize,
    ) -> bool {
        unsafe { *user.cast::<u64>() += 1 };
        true
    }
    let dir = tempfile::tempdir().unwrap();
    let points = (0..750_000i64)
        .flat_map(|t| {
            let x = 4 * t;
            [
                Point::new(x, 0),
                Point::new(x, 1_000),
                Point::new(x + 2, 1_000),
                Point::new(x + 2, 0),
            ]
        })
        .collect();
    let comb = Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    });
    let path = write_oas(dir.path(), "comb", vec![comb]);
    let query = |budget: u64| -> Result<u64, String> {
        let mut err: *mut RectilisError = ptr::null_mut();
        let handle =
            unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), budget, &raw mut err) };
        assert!(!handle.is_null(), "{}", unsafe { message(err) });
        let mut polygons = 0u64;
        let ok = unsafe {
            rectilis_query_polygons(
                handle,
                0,
                ptr::null(),
                false,
                Some(count),
                (&raw mut polygons).cast(),
                &raw mut err,
            )
        };
        unsafe { rectilis_index_close(handle) };
        if ok {
            Ok(polygons)
        } else {
            let code = unsafe { CStr::from_ptr(rectilis_error_code(err)) }
                .to_string_lossy()
                .into_owned();
            unsafe { rectilis_error_free(err) };
            Err(code)
        }
    };
    assert_eq!(query(0), Ok(1), "the default budget holds the comb");
    assert_eq!(query(64 << 20), Err("budget_exceeded".to_string()));
}

/// A walk that holds more instance blocks at once than its handle's budget allows is refused
/// before the query runs, with the code and the limit the command line's clip gives it: eight
/// levels of 600,000 offsets hold about 77 MB from the top, over the 64 MiB the least budget
/// gives a flat query.
#[test]
fn a_held_chain_over_the_budget_is_refused_before_the_query_runs() {
    unsafe extern "C" fn count(
        user: *mut c_void,
        _layer: u64,
        _datatype: u64,
        _xy: *const i64,
        _points: usize,
    ) -> bool {
        unsafe { *user.cast::<u64>() += 1 };
        true
    }
    let dir = tempfile::tempdir().unwrap();
    let mut cells = vec![Cell {
        name: "SQ".into(),
        elements: vec![rectangle(1, 0, 0, 10, 10)],
        properties: vec![],
        name_properties: vec![],
    }];
    let mut below = "SQ".to_string();
    for level in 0..8 {
        let name = format!("C{level}");
        let offsets = (0..600_000i64).map(|i| Point::new(i * 1_000, 0)).collect();
        cells.push(Cell {
            name: name.clone(),
            elements: vec![Element::Placement(Placement {
                cell: NameRef::Name(below.clone()),
                at: Point::new(0, 0),
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: Some(Repetition::Explicit { offsets }),
                properties: vec![],
            })],
            properties: vec![],
            name_properties: vec![],
        });
        below = name;
    }
    let path = write_cells(dir.path(), "deep", cells);
    // Built at the default budget, which a cell of 600,000 instances needs, and read at the least.
    let built = unsafe { open(&path) };
    unsafe { rectilis_index_close(built) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let handle = unsafe { rectilis_index_open(path.as_ptr(), ptr::null(), 64 << 20, &raw mut err) };
    assert!(!handle.is_null(), "{}", unsafe { message(err) });
    let top = unsafe { top_of(handle) };
    let region = RectilisRect {
        x1: 0,
        y1: 0,
        x2: 500,
        y2: 500,
    };
    let mut polygons = 0u64;
    let ok = unsafe {
        rectilis_query_polygons(
            handle,
            top,
            &raw const region,
            false,
            Some(count),
            (&raw mut polygons).cast(),
            &raw mut err,
        )
    };
    unsafe { rectilis_index_close(handle) };
    assert!(!ok);
    assert_eq!(polygons, 0, "the query ran");
    let (code, exit, is_limit) = unsafe { coded(err) };
    assert_eq!(
        (code.as_str(), exit, is_limit),
        ("held_over_budget", 1, true)
    );
}

/// Two rules and a limit the first reaches: one rule walked and the answer marked stopped, as
/// Python and the engine's own check report it.
#[test]
fn a_limit_reached_in_the_first_rule_walks_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_oas(
        dir.path(),
        "narrow",
        vec![rectangle(1, 0, 0, 100, 100), rectangle(1, 130, 0, 100, 100)],
    );
    let handle = unsafe { open(&path) };
    let mut err: *mut RectilisError = ptr::null_mut();
    let rules = [space(1, 0, 50), space(1, 0, 60)];
    let found = unsafe {
        rectilis_check(
            handle,
            0,
            rules.as_ptr(),
            rules.len(),
            ptr::null(),
            0,
            1,
            &raw mut err,
        )
    };
    assert!(!found.is_null(), "{}", unsafe { message(err) });
    let summary = unsafe { summary_of(found) };
    assert_eq!(summary.rules, 1);
    assert_eq!(summary.findings, 1);
    assert_eq!(summary.stopped, 1);
    unsafe {
        rectilis_findings_free(found);
        rectilis_index_close(handle);
    }
}
