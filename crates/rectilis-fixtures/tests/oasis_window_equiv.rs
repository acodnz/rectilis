// SPDX-License-Identifier: MIT OR Apache-2.0
//! Every fixture parses the same whatever the CBLOCK inflate window: with each
//! `max_record_bytes` below, a parse either equals the default-window parse, or fails with
//! `RecordTooLarge` because a record does not fit the window, or fails exactly as the default
//! parse does.
use rectilis_fixtures::{oasis_cases, oasis_raw_cases};
use rectilis_oasis::{
    NameMode, OasisError, ReadOptions, Validation, WriteOptions, parse_oasis, write_oasis,
};

const WINDOWS: [u64; 15] = [1, 2, 3, 5, 8, 13, 16, 24, 32, 48, 64, 100, 128, 256, 1024];

#[derive(Default)]
struct Tally {
    equal: u64,
    too_large: u64,
    same_error: u64,
}

fn check(name: &str, bytes: &[u8], tally: &mut Tally) {
    let base = parse_oasis(bytes, &ReadOptions::default());
    for w in WINDOWS {
        let opts = ReadOptions {
            max_record_bytes: w,
            ..ReadOptions::default()
        };
        match (&base, parse_oasis(bytes, &opts)) {
            (Ok(a), Ok(b)) => {
                assert_eq!(a, &b, "{name}, window {w}");
                tally.equal += 1;
            }
            (_, Err(OasisError::RecordTooLarge { .. })) => tally.too_large += 1,
            (Err(a), Err(b)) => {
                assert_eq!(format!("{a:?}"), format!("{b:?}"), "{name}, window {w}");
                tally.same_error += 1;
            }
            (a, b) => panic!(
                "{name}, window {w}: {:?} vs {:?}",
                a.as_ref().err(),
                b.err()
            ),
        }
    }
}

#[test]
fn every_window_size_matches_the_default() {
    let mut tally = Tally::default();
    for case in oasis_cases() {
        for names in [
            NameMode::Inline,
            NameMode::ImplicitNumbers,
            NameMode::ExplicitNumbers,
        ] {
            for strict in [false, true] {
                for use_modal in [false, true] {
                    let opts = WriteOptions {
                        names,
                        strict,
                        cblocks: true,
                        validation: Validation::Crc32,
                        table_offsets_in_end: strict,
                        use_modal,
                    };
                    let mut bytes = Vec::new();
                    if write_oasis(&case.library, &opts, &mut bytes).is_ok() {
                        check(case.name, &bytes, &mut tally);
                    }
                }
            }
        }
    }
    for case in oasis_raw_cases() {
        check(case.name, &case.bytes, &mut tally);
    }
    // The sweep must exercise both outcomes, not pass vacuously.
    assert!(tally.equal > 500, "equal {}", tally.equal);
    assert!(tally.too_large > 100, "too large {}", tally.too_large);
    eprintln!(
        "equal={} too_large={} same_error={}",
        tally.equal, tally.too_large, tally.same_error
    );
}
