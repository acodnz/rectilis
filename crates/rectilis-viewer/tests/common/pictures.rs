// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pictures of 512 x 512 pixels, compared as the golden tests compare them: by the share of pixels
//! that differ by over [`CHANNEL_TOLERANCE`] in some channel. Shared by `golden.rs` and
//! `view_render.rs`.
#![allow(dead_code)]
use std::fs;
use std::path::{Path, PathBuf};

/// Pixels differing by more than this in some channel count as mismatched.
pub const CHANNEL_TOLERANCE: u8 = 48;
/// The most mismatched pixels, in per cent, in the central eighth of a top.
pub const EIGHTH_LIMIT: f64 = 1.0;
/// The side of every picture compared.
pub const SIDE: u32 = 512;

/// `target/golden-failures`, beside the target directory's `tmp` that cargo hands integration tests.
pub fn failure_dir() -> PathBuf {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    tmp.parent().unwrap_or(tmp).join("golden-failures")
}

/// The pictures the failure files hold.
pub fn write_png(path: &Path, rgba: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(file, SIDE, SIDE);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(rgba)
        .unwrap();
}

/// A PNG of [`SIDE`] x [`SIDE`] as RGBA8.
pub fn read_png(path: &Path) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(
        fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    ));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().expect("a bounded picture")];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(
        (info.width, info.height),
        (SIDE, SIDE),
        "{}",
        path.display()
    );
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => panic!("unexpected colour type {other:?} in {}", path.display()),
    }
}

/// The share of pixels, in per cent, whose largest channel difference (red, green or blue) is
/// over [`CHANNEL_TOLERANCE`].
pub fn mismatch(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "pictures of different sizes");
    let pixels = a.len() / 4;
    let bad = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > CHANNEL_TOLERANCE))
        .count();
    100.0 * bad as f64 / pixels as f64
}

/// The most pixels of the outline band, in per cent, that one picture outlines and the other does
/// not ([`outline_mismatch`]). An outline is a thin share of a picture, so a fault that loses
/// outlines along a whole seam can stay under [`EIGHTH_LIMIT`] of the picture and still be a
/// large share of the band. What stays under this is the shading of a dashed slanted outline's
/// ends, which an area-sampled picture smooths and a multisampled one steps.
pub const OUTLINE_LIMIT: f64 = 2.0;

/// The largest difference of two pixels in red, green or blue.
fn distance(p: &[u8], q: &[u8]) -> u8 {
    (0..3).map(|c| p[c].abs_diff(q[c])).max().unwrap_or(0)
}

/// The share of the outline band, in per cent, that one of `a` and `b` (the same view drawn with
/// its outlines by two surfaces) outlines and the other does not, and how many pixels the band
/// holds. The band is every pixel where `a` or `b` differs from `plain`, the view drawn without
/// outlines, by over [`CHANNEL_TOLERANCE`]: the pixels either surface outlined. A pixel of it is
/// outlined by one alone when the other is within the tolerance of `plain` there and the one
/// differs from `plain` by over twice it. A pixel both outline, shaded differently (the edge of a
/// slanted outline, which a multisampled and an area-sampled picture cover by other shares), is
/// left to [`mismatch`]. `None` when neither outlines any pixel.
pub fn outline_mismatch(a: &[u8], b: &[u8], plain: &[u8]) -> Option<(f64, usize)> {
    assert!(
        a.len() == b.len() && b.len() == plain.len(),
        "pictures of different sizes"
    );
    let (mut band, mut alone) = (0usize, 0usize);
    for ((p, q), r) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .zip(plain.as_chunks::<4>().0)
    {
        let (dp, dq) = (distance(p, r), distance(q, r));
        if dp > CHANNEL_TOLERANCE || dq > CHANNEL_TOLERANCE {
            band += 1;
            let twice = 2 * u16::from(CHANNEL_TOLERANCE);
            let only =
                |mine: u8, theirs: u8| u16::from(mine) > twice && theirs <= CHANNEL_TOLERANCE;
            alone += usize::from(only(dp, dq) || only(dq, dp));
        }
    }
    (band > 0).then(|| (100.0 * alone as f64 / band as f64, band))
}

/// Pixels that differ over the tolerance in white, the rest the viewer's picture at a quarter.
pub fn difference(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .flat_map(|(p, q)| {
            if (0..3).any(|c| p[c].abs_diff(q[c]) > CHANNEL_TOLERANCE) {
                [255, 255, 255, 255]
            } else {
                [p[0] / 4, p[1] / 4, p[2] / 4, 255]
            }
        })
        .collect()
}

/// The views the rule gives for a top cell's box `[x1, y1, x2, y2]`: the smallest `k` with
/// `512 x 2^k` at least 9/8 of the longer side (so the layout is padded by 1/16 of it on each side),
/// centred on the box's middle (rounded down); then the same centre at `k - 3`, the central eighth.
pub fn rule(bbox: [i64; 4]) -> [[i64; 4]; 2] {
    let [x1, y1, x2, y2] = bbox;
    let side = (x2 - x1).max(y2 - y1);
    // `512 * 2^k` as a rational: `num / den`, with k from -9 up.
    let mut k = -9i32;
    let width = |k: i32| -> (i64, i64) {
        if k >= 0 {
            (512i64 << k, 1)
        } else {
            (512, 1i64 << -k)
        }
    };
    loop {
        let (n, d) = width(k);
        if n * 8 >= side * 9 * d {
            break;
        }
        k += 1;
    }
    let around = |k: i32| {
        let (n, d) = width(k);
        assert_eq!(
            n % (2 * d),
            0,
            "a box 512 x 2^{k} dbu has no whole-dbu corners"
        );
        let half = n / d / 2;
        let (cx, cy) = ((x1 + x2).div_euclid(2), (y1 + y2).div_euclid(2));
        [cx - half, cy - half, cx + half, cy + half]
    };
    [around(k), around(k - 3)]
}
