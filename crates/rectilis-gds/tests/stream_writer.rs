// SPDX-License-Identifier: MIT OR Apache-2.0
use std::io::ErrorKind;

use rectilis_gds::{GdsWriter, Library, parse_library, write_library};

fn expected_bytes(lib: &Library) -> Vec<u8> {
    let mut v = Vec::new();
    write_library(lib, &mut v).unwrap();
    v
}

fn libraries() -> Vec<(String, Library)> {
    let mut libs: Vec<(String, Library)> = rectilis_fixtures::cases()
        .into_iter()
        .map(|c| (c.name.to_string(), c.library))
        .collect();
    libs.extend((0..20).map(|seed| {
        (
            format!("random {seed}"),
            rectilis_fixtures::random_library(seed),
        )
    }));
    libs
}

fn new_writer(lib: &Library) -> GdsWriter<Vec<u8>> {
    GdsWriter::new(
        Vec::new(),
        &lib.name,
        lib.user_units_per_dbu,
        lib.meters_per_dbu,
    )
    .unwrap()
}

#[test]
fn stream_writer_matches_write_library() {
    for (name, lib) in libraries() {
        let mut w = new_writer(&lib);
        for s in &lib.structures {
            w.write_structure(s).unwrap();
        }
        assert_eq!(w.finish().unwrap(), expected_bytes(&lib), "{name}");
    }
}

#[test]
fn elements_written_one_at_a_time_parse_back() {
    for (name, lib) in libraries() {
        let mut w = new_writer(&lib);
        for s in &lib.structures {
            w.begin_structure(&s.name).unwrap();
            for e in &s.elements {
                w.element(e).unwrap();
            }
            w.end_structure().unwrap();
        }
        let bytes = w.finish().unwrap();
        assert_eq!(parse_library(&bytes).unwrap(), lib, "{name}");
    }
}

#[test]
fn misordered_calls_are_invalid_input() {
    let lib = rectilis_fixtures::cases().remove(0).library;
    let element = &lib.structures[0].elements[0];

    let mut w = new_writer(&lib);
    assert_eq!(
        w.element(element).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        w.end_structure().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );

    w.begin_structure("A").unwrap();
    assert_eq!(
        w.begin_structure("B").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        w.write_structure(&lib.structures[0]).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(w.finish().unwrap_err().kind(), ErrorKind::InvalidInput);
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `write_library` output (name, FNV-1a, length): recorded before it was rebuilt on `GdsWriter`
/// for the cases up to `random 19`; `dense_tile` was added later, from the output at the time.
const GOLDEN: &[(&str, u64, usize)] = &[
    ("boxes_layers", 0x6dd188a5bcb783dd, 1074),
    ("polygons_45", 0xa56be916db47b1b4, 490),
    ("polygons_any_angle", 0xb953729c6435610a, 376),
    ("paths_manhattan", 0xd6426aa4b12a5730, 496),
    ("paths_round_and_diagonal", 0x489c096adcd87673, 432),
    ("sref_orthogonal", 0xebeba55c08f06b71, 640),
    ("sref_mag_angle", 0x4c4b6969df1ad7ef, 432),
    ("aref_grid", 0xd4021da1cef228a6, 534),
    ("aref_skewed", 0x96e7903e8b392cf8, 356),
    ("texts", 0x97181cc8ab9265aa, 666),
    ("big_polygon_8191", 0x4d04dc2d36f7285e, 65670),
    ("big_polygon_multi_xy", 0x17bbf349328db0f3, 160162),
    ("deep_hierarchy", 0xa63be38eb26e0f2e, 5436),
    ("multi_top_unused", 0x5a64ee867c02d495, 534),
    ("properties", 0x95ee12efe412dc8b, 556),
    ("units_quarter_nm", 0x5862f41fd17b555b, 238),
    ("strans_abs_flags", 0xe4782604e7593a69, 1030),
    ("duplicate_structure_names", 0x4ceae5386bb66783, 364),
    ("dense_tile", 0x4287532e4bf58c0f, 76912),
    ("random 0", 0xb4522c89f139ce40, 45210),
    ("random 1", 0x3acee74950bee509, 36562),
    ("random 2", 0xb4337659fde18774, 16910),
    ("random 3", 0x3e47721eebe2a5b0, 8924),
    ("random 4", 0xc2276c2da3960a72, 54094),
    ("random 5", 0x453fce9832fd9194, 17650),
    ("random 6", 0x55310687db81038b, 26012),
    ("random 7", 0x91ec769bb84f8e08, 14014),
    ("random 8", 0xe1a2fb386f7fe2a6, 21650),
    ("random 9", 0xe10abeb128edadbb, 37020),
    ("random 10", 0xcb72ad5b3956bce4, 27446),
    ("random 11", 0xbb470a679318fb60, 27376),
    ("random 12", 0x30cafd945e6e7d16, 11250),
    ("random 13", 0x528f046b594ce79b, 22756),
    ("random 14", 0x0caa70c0b302d37a, 44150),
    ("random 15", 0x271f2a74ccf4bc58, 27320),
    ("random 16", 0x9e30670535f44c02, 56552),
    ("random 17", 0x19b23d56220d80b1, 54098),
    ("random 18", 0xf1095a85abb9f239, 15220),
    ("random 19", 0x2c77a171bffdabf2, 9634),
];

#[test]
fn write_library_bytes_match_pre_streaming_golden() {
    let libs = libraries();
    assert_eq!(libs.len(), GOLDEN.len());
    for ((name, lib), &(gname, hash, len)) in libs.iter().zip(GOLDEN) {
        assert_eq!(name, gname);
        let bytes = expected_bytes(lib);
        assert_eq!((fnv1a(&bytes), bytes.len()), (hash, len), "{name}");
    }
}

/// A sink that fails after `budget` bytes.
#[derive(Debug)]
struct Failing {
    budget: usize,
}

impl std::io::Write for Failing {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.budget {
            return Err(std::io::Error::other("sink full"));
        }
        self.budget -= buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn writer_is_unusable_after_an_error() {
    let lib = rectilis_fixtures::cases().remove(0).library;
    let header_len = {
        let w = new_writer(&lib);
        w.finish().unwrap().len() - 4
    };
    // Room for the header and BGNSTR/STRNAME, but not for a whole element.
    let mut w = GdsWriter::new(
        Failing {
            budget: header_len + 28 + 6 + 10,
        },
        &lib.name,
        lib.user_units_per_dbu,
        lib.meters_per_dbu,
    )
    .unwrap();
    w.begin_structure("A").unwrap();
    assert!(w.element(&lib.structures[0].elements[0]).is_err());
    assert_eq!(
        w.end_structure().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        w.begin_structure("B").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(w.finish().unwrap_err().kind(), ErrorKind::InvalidInput);
}
