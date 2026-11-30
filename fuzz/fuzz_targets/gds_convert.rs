// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use std::io::sink;

use libfuzzer_sys::fuzz_target;
use rectilis_gds::{GdsWriter, scan_structures, structure_elements};
use rectilis_oasis::{OasisStreamWriter, StreamWriteOptions, element_from_gds, outline_of};

/// Structures and elements handled per input; they keep one input from running long.
const MAX_STRUCTURES: usize = 256;
const MAX_ELEMENTS: usize = 100_000;

// The GDSII path of `rewrite`: scan the structures, stream each one's elements, convert them to
// OASIS and write them, and write the same elements back out as GDSII. Everything may fail;
// nothing may panic or run away.
fuzz_target!(|data: &[u8]| {
    let Ok((_, spans)) = scan_structures(data) else {
        return;
    };
    let Ok(mut oasis) =
        OasisStreamWriter::new(sink(), "1.0", 1000.0, StreamWriteOptions::default())
    else {
        return;
    };
    let Ok(mut gds) = GdsWriter::new(sink(), "FUZZ", 1.0, 1e-9) else {
        return;
    };
    let mut seen = 0usize;
    for span in spans.iter().take(MAX_STRUCTURES) {
        let Ok((name, elements)) = structure_elements(data, span) else {
            continue;
        };
        let oasis_open = oasis.begin_cell(&name, &[]).is_ok();
        let gds_open = gds.begin_structure(&name).is_ok();
        for element in elements {
            seen += 1;
            if seen > MAX_ELEMENTS {
                return;
            }
            let Ok(element) = element else {
                break;
            };
            if gds_open && gds.element(&element).is_err() {
                return;
            }
            if let Ok(Some(converted)) = element_from_gds(&element, 64) {
                let _ = outline_of(&converted, 64);
                if oasis_open && oasis.element(&converted).is_err() {
                    return;
                }
            }
        }
        if oasis_open && oasis.end_cell().is_err() {
            return;
        }
        if gds_open && gds.end_structure().is_err() {
            return;
        }
    }
    let _ = oasis.finish();
    let _ = gds.finish();
});
