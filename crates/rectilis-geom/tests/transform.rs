// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Transform};

#[test]
fn rotate_90_then_translate() {
    let t = Transform {
        mirror_x: false,
        rotation_deg: 90.0,
        magnification: 1.0,
        dx: 10.0,
        dy: 0.0,
    };
    assert_eq!(t.apply(Point::new(5, 0)), Point::new(10, 5));
}

#[test]
fn mirror_is_applied_before_rotation() {
    let t = Transform {
        mirror_x: true,
        rotation_deg: 90.0,
        magnification: 1.0,
        dx: 0.0,
        dy: 0.0,
    };
    // mirror (1,2)->(1,-2), then rotate 90 -> (2,1)
    assert_eq!(t.apply(Point::new(1, 2)), Point::new(2, 1));
}

#[test]
fn magnification_and_rounding_half_away_from_zero() {
    let t = Transform {
        mirror_x: false,
        rotation_deg: 0.0,
        magnification: 0.5,
        dx: 0.0,
        dy: 0.0,
    };
    assert_eq!(t.apply(Point::new(3, -3)), Point::new(2, -2));
}

#[test]
fn composition_matches_sequential_application() {
    let a = Transform {
        mirror_x: true,
        rotation_deg: 30.0,
        magnification: 2.0,
        dx: 7.0,
        dy: -3.0,
    };
    let b = Transform {
        mirror_x: false,
        rotation_deg: 90.0,
        magnification: 1.5,
        dx: 100.0,
        dy: 50.0,
    };
    let ab = a.then(&b);
    for &(x, y) in &[(0, 0), (13, 7), (-1000, 250)] {
        let (sx, sy) = a.apply_f64(x as f64, y as f64);
        let (ex, ey) = b.apply_f64(sx, sy);
        let (cx, cy) = ab.apply_f64(x as f64, y as f64);
        assert!((ex - cx).abs() < 1e-6 && (ey - cy).abs() < 1e-6);
    }
}

#[test]
fn composition_with_mirrored_outer_transform() {
    let a = Transform {
        mirror_x: false,
        rotation_deg: 30.0,
        magnification: 2.0,
        dx: 7.0,
        dy: -3.0,
    };
    let b = Transform {
        mirror_x: true,
        rotation_deg: 45.0,
        magnification: 0.5,
        dx: -4.0,
        dy: 9.0,
    };
    let ab = a.then(&b);
    for &(x, y) in &[(0, 0), (13, 7), (-1000, 250)] {
        let (sx, sy) = a.apply_f64(x as f64, y as f64);
        let (ex, ey) = b.apply_f64(sx, sy);
        let (cx, cy) = ab.apply_f64(x as f64, y as f64);
        assert!((ex - cx).abs() < 1e-6 && (ey - cy).abs() < 1e-6);
    }
}

#[test]
fn orthogonality() {
    assert!(
        Transform {
            rotation_deg: 270.0,
            ..Transform::IDENTITY
        }
        .is_orthogonal()
    );
    assert!(
        !Transform {
            rotation_deg: 45.0,
            ..Transform::IDENTITY
        }
        .is_orthogonal()
    );
    assert!(
        !Transform {
            magnification: 2.0,
            ..Transform::IDENTITY
        }
        .is_orthogonal()
    );
}
