// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};
use rectilis_viewer::camera::{BoxZoom, Camera, SCALE_MAX, SCALE_MIN};

const ONE: i128 = 65_536;

fn at(x: i64, y: i64, scale: f64, size: [u32; 2]) -> Camera {
    Camera::new((i128::from(x) * ONE, i128::from(y) * ONE), scale, size)
}

#[test]
fn zoom_about_keeps_point_fixed() {
    let mut cam = at(1_000_000, -250_000, 8.0, [1000, 800]);
    let px = [123.0, 456.0];
    let before = cam.screen_to_world(px);
    for factor in [2.5, 0.4, 1.7, 1.0 / 1.7, 3.0, 1.0 / 3.0] {
        cam.zoom_about(px, factor);
        let now = cam.screen_to_world(px);
        // The world point under the cursor is fixed to within the floor to whole dbu.
        assert!((now.x - before.x).abs() <= 1, "x {} -> {}", before.x, now.x);
        assert!((now.y - before.y).abs() <= 1, "y {} -> {}", before.y, now.y);
    }
    let s = cam.scale();
    cam.zoom_about(px, 2.0);
    assert_eq!(cam.scale(), s / 2.0);
}

#[test]
fn zoom_about_ignores_a_bad_factor() {
    let mut cam = at(0, 0, 4.0, [100, 100]);
    for f in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        cam.zoom_about([10.0, 10.0], f);
        assert_eq!(cam.scale(), 4.0);
    }
}

#[test]
fn camera_precision_near_2_pow_62() {
    let base = 1i64 << 62;
    let cam = at(base, -base, 0.125, [1000, 800]);
    assert_eq!(cam.screen_to_world([500.0, 400.0]), Point::new(base, -base));
    // Eight pixels at 1/8 dbu per pixel are exactly one dbu: no f64 rounding at 2^62.
    assert_eq!(
        cam.screen_to_world([508.0, 392.0]),
        Point::new(base + 1, -base + 1)
    );
    assert_eq!(
        cam.world_to_screen(Point::new(base + 1, -base)),
        [508.0, 400.0]
    );
    assert_eq!(
        cam.world_to_screen(Point::new(base, -base + 1)),
        [500.0, 392.0]
    );
}

#[test]
fn screen_to_world_floors_and_saturates() {
    // A centre at half a dbu: the pixel under it floors.
    let cam = Camera::new((ONE / 2, -ONE / 2), 1.0, [10, 10]);
    assert_eq!(cam.screen_to_world([5.0, 5.0]), Point::new(0, -1));
    let far = at(i64::MAX, i64::MIN, SCALE_MAX, [100, 100]);
    let p = far.screen_to_world([0.0, 0.0]);
    assert!(p.x < i64::MAX && p.y > i64::MIN);
    let q = far.screen_to_world([100.0, 100.0]);
    assert_eq!((q.x, q.y), (i64::MAX, i64::MIN));
    let v = far.visible();
    assert!(v.min.x <= v.max.x && v.min.y <= v.max.y);
}

#[test]
fn pan_moves_content_with_the_pointer() {
    let mut cam = at(0, 0, 2.0, [100, 100]);
    // Dragging right and down moves the content right and down, so the centre goes left and up.
    cam.pan_px([10.0, 10.0]);
    assert_eq!(cam.centre(), (-20 * ONE, 20 * ONE));
    cam.pan_px([-10.0, -10.0]);
    assert_eq!(cam.centre(), (0, 0));
    cam.pan_px([f32::NAN, f32::INFINITY]);
    assert_eq!(cam.centre(), (0, 0));
}

#[test]
fn visible_is_the_window_in_world_units() {
    let cam = at(100, 200, 2.0, [100, 50]);
    let v = cam.visible();
    assert_eq!(
        v,
        Rect {
            min: Point::new(0, 150),
            max: Point::new(200, 250)
        }
    );
}

#[test]
fn scale_is_clamped() {
    assert_eq!(at(0, 0, 1e-30, [10, 10]).scale(), SCALE_MIN);
    assert_eq!(at(0, 0, 1e30, [10, 10]).scale(), SCALE_MAX);
    assert_eq!(at(0, 0, f64::NAN, [10, 10]).scale(), 1.0);
    assert_eq!(SCALE_MIN, 2f64.powi(-10));
    assert_eq!(SCALE_MAX, 2f64.powi(56));
    let mut cam = at(0, 0, 1.0, [10, 10]);
    cam.zoom_about([5.0, 5.0], 1e300);
    assert_eq!(cam.scale(), SCALE_MIN);
    cam.zoom_about([5.0, 5.0], 1e-300);
    assert_eq!(cam.scale(), SCALE_MAX);
    // Fitting a one-dbu rectangle gives the scale that fills the window, within the limits.
    let mut cam = at(0, 0, 1.0, [1000, 1000]);
    cam.fit(Rect::from_points(Point::new(5, 5), Point::new(5, 5)), 0.0);
    assert_eq!(cam.scale(), SCALE_MIN.max(1.0 / 1000.0));
}

#[test]
fn fit_shows_whole_rect() {
    let rect = Rect::from_points(Point::new(-1000, 40), Point::new(9000, 5040));
    let mut cam = Camera::new((0, 0), 1.0, [800, 600]);
    cam.fit(rect, 20.0);
    let v = cam.visible();
    assert!(v.min.x <= rect.min.x && v.max.x >= rect.max.x, "{v:?}");
    assert!(v.min.y <= rect.min.y && v.max.y >= rect.max.y, "{v:?}");
    for p in [rect.min, rect.max] {
        let [sx, sy] = cam.world_to_screen(p);
        assert!((19.99..=780.01).contains(&sx), "{sx}");
        assert!((19.99..=580.01).contains(&sy), "{sy}");
    }
    // It is the tight fit: the wide axis fills the space inside the margin.
    let [x0, _] = cam.world_to_screen(Point::new(rect.min.x, 0));
    let [x1, _] = cam.world_to_screen(Point::new(rect.max.x + 1, 0));
    assert!((x1 - x0 - 760.0).abs() < 0.01, "{}", x1 - x0);
    assert_eq!(cam.size(), [800, 600]);
}

#[test]
fn zero_size_camera_is_usable() {
    let mut cam = Camera::new((0, 0), 1.0, [0, 0]);
    let r = Rect::from_points(Point::new(0, 0), Point::new(100, 100));
    cam.fit(r, 10.0);
    cam.pan_px([3.0, 4.0]);
    cam.zoom_about([0.0, 0.0], 2.0);
    let v = cam.visible();
    assert!(v.min.x <= v.max.x && v.min.y <= v.max.y);
    let _ = cam.screen_to_world([0.0, 0.0]);
    let [x, y] = cam.world_to_screen(Point::new(1, 1));
    assert!(x.is_finite() && y.is_finite());
    assert!(cam.scale() >= SCALE_MIN && cam.scale() <= SCALE_MAX);
    cam.set_size([640, 480]);
    cam.fit(r, 10.0);
    cam.set_size([0, 480]);
    cam.fit(r, 1e9);
    assert!(cam.scale().is_finite());
}

#[test]
fn extreme_pan_and_zoom_saturate_without_panicking() {
    // Reproduces a debug overflow: a huge pan from the edge of the centre range.
    let mut cam = Camera::new((-(1i128 << 79), 0), SCALE_MAX, [100, 100]);
    cam.pan_px([1e30, 0.0]);
    assert_eq!(cam.centre().0, -(1i128 << 79));
    cam.pan_px([-1e30, 1e30]);
    assert_eq!(cam.centre().0, 1i128 << 79);
    assert_eq!(cam.centre().1, 1i128 << 79);
    cam.pan_px([f32::MAX, -f32::MAX]);
    // A zoom about a far-off pixel with a large scale change.
    let mut cam = Camera::new((1i128 << 79, -(1i128 << 79)), SCALE_MAX, [100, 100]);
    cam.zoom_about([f32::MAX, f32::MAX], 1e300);
    cam.zoom_about([-f32::MAX, f32::MAX], 1e-300);
    cam.zoom_about([3.0e30, -3.0e30], 2.0);
    let (x, y) = cam.centre();
    assert!(x.abs() <= 1i128 << 79 && y.abs() <= 1i128 << 79);
    let mut cam = Camera::new((0, 0), SCALE_MAX, [100, 100]);
    cam.zoom_about([1.0e20, 1.0e20], 2.0f64.powi(60));
    assert_eq!(cam.scale(), SCALE_MAX / 2.0f64.powi(60));
    let _ = (
        cam.visible(),
        cam.world_to_screen(Point::new(i64::MAX, i64::MIN)),
    );
}

// ---------------------------------------------------------------------------------------
// Zoom box.
// ---------------------------------------------------------------------------------------

const MIN_BOX: f32 = 8.0;

#[test]
fn zoom_box_direction_picks_in_or_out() {
    let cam = at(0, 0, 4.0, [1000, 800]);
    let mid = [500.0, 400.0];
    let corner = |dx: f32, dy: f32| [mid[0] + dx, mid[1] + dy];
    // Only up and to the left zooms out; every other way zooms in.
    for (to, out) in [
        (corner(200.0, 100.0), false),
        (corner(200.0, -100.0), false),
        (corner(-200.0, 100.0), false),
        (corner(-200.0, -100.0), true),
    ] {
        let z = cam.box_zoom(mid, to, MIN_BOX).expect("a box");
        assert_eq!(z.out, out, "to {to:?}");
    }
    // A box smaller than the minimum both ways is a click, not a zoom.
    assert_eq!(cam.box_zoom(mid, corner(-5.0, 7.0), MIN_BOX), None);
    assert_eq!(cam.box_zoom(mid, [f32::NAN, 0.0], MIN_BOX), None);
}

#[test]
fn zoom_box_in_fits_the_box() {
    let mut cam = at(1_000_000, -250_000, 8.0, [1000, 800]);
    // 200 x 100 pixels: wider than the window's shape, so its width fills the window.
    let (from, to) = ([100.0, 300.0], [300.0, 400.0]);
    let z = cam.box_zoom(from, to, MIN_BOX).expect("a box");
    assert_eq!(
        z,
        BoxZoom {
            out: false,
            factor: 5.0
        }
    );
    let left = cam.screen_to_world([100.0, 350.0]);
    let right = cam.screen_to_world([300.0, 350.0]);
    let middle = cam.screen_to_world([200.0, 350.0]);
    cam.zoom_box(from, to, MIN_BOX);
    assert_eq!(cam.scale(), 8.0 / 5.0);
    let near = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).abs() <= 1.0 && (p[1] - q[1]).abs() <= 1.0;
    assert!(near(cam.world_to_screen(middle), [500.0, 400.0]));
    assert!(near(cam.world_to_screen(left), [0.0, 400.0]));
    assert!(near(cam.world_to_screen(right), [1000.0, 400.0]));
}

#[test]
fn zoom_box_out_is_the_opposite_of_in() {
    let mut cam = at(1_000_000, -250_000, 8.0, [1000, 800]);
    let seen = cam.visible();
    // Dragged up and left over 250 x 100 pixels: drawn the other way it would zoom in by four,
    // so it zooms out by four, and the old view's width fills the box's.
    let (from, to) = ([700.0, 600.0], [450.0, 500.0]);
    let z = cam.box_zoom(from, to, MIN_BOX).expect("a box");
    assert_eq!(
        z,
        BoxZoom {
            out: true,
            factor: 4.0
        }
    );
    cam.zoom_box(from, to, MIN_BOX);
    assert_eq!(cam.scale(), 32.0);
    let lo = cam.world_to_screen(Point::new(seen.min.x, seen.max.y));
    let hi = cam.world_to_screen(Point::new(seen.max.x, seen.min.y));
    assert!(
        (lo[0] - 450.0).abs() <= 1.0 && (hi[0] - 700.0).abs() <= 1.0,
        "{lo:?} {hi:?}"
    );
    assert!(
        (lo[1] - 450.0).abs() <= 1.0 && (hi[1] - 650.0).abs() <= 1.0,
        "{lo:?} {hi:?}"
    );
}

#[test]
fn zoom_box_out_undoes_zoom_box_in() {
    let start = at(1_000_000, -250_000, 8.0, [1000, 800]);
    let mut cam = start;
    // The window's shape, so the box maps onto the window exactly.
    cam.zoom_box([100.0, 100.0], [350.0, 300.0], MIN_BOX);
    cam.zoom_box([350.0, 300.0], [100.0, 100.0], MIN_BOX);
    assert_eq!(cam.scale(), start.scale());
    let (a, b) = (cam.centre(), start.centre());
    assert!(
        (a.0 - b.0).abs() <= ONE && (a.1 - b.1).abs() <= ONE,
        "{a:?} {b:?}"
    );
}

#[test]
fn zoom_box_of_a_thin_box_follows_its_long_side() {
    // A slip one pixel high zooms by its width, both ways, not by its height.
    let cam = at(0, 0, 4.0, [1000, 800]);
    let out = cam
        .box_zoom([600.0, 400.0], [100.0, 399.0], MIN_BOX)
        .expect("a box");
    assert_eq!(
        out,
        BoxZoom {
            out: true,
            factor: 2.0
        }
    );
    let flat = cam
        .box_zoom([100.0, 400.0], [600.0, 400.0], MIN_BOX)
        .expect("a box");
    assert_eq!(
        flat,
        BoxZoom {
            out: false,
            factor: 2.0
        }
    );
}

/// A view recorded off a camera the user moved, and fitted again in a window of the same size,
/// frames the same place, so a view saved and reopened does not drift outward by a margin each
/// time. A box is in whole database units, so that is the only error allowed: one unit across the
/// framed width, and a unit at each corner.
#[test]
fn framing_is_what_a_fit_turns_back_into_the_camera() {
    for (size, scale) in [([640, 480], 3.7), ([1175, 950], 0.25), ([300, 900], 1234.5)] {
        let cam = at(123_456, -98_765, scale, size);
        let mut again = Camera::new((0, 0), 1.0, size);
        again.fit(cam.framed(12.0), 12.0);
        let avail = f64::from(size[0].min(size[1]) - 24);
        assert!(
            (again.scale() - cam.scale()).abs() <= 1.0 / avail,
            "{size:?}: scale {} became {}",
            cam.scale(),
            again.scale()
        );
        let (a, b) = (cam.visible(), again.visible());
        for (p, q) in [(a.min, b.min), (a.max, b.max)] {
            assert!(
                (p.x - q.x).abs() <= 1 && (p.y - q.y).abs() <= 1,
                "{size:?}: {a:?} became {b:?}"
            );
        }
    }
}
