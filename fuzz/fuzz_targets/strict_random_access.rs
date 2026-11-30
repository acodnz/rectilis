// SPDX-License-Identifier: MIT OR Apache-2.0
#![no_main]

use std::io::sink;

use libfuzzer_sys::fuzz_target;
use rectilis_oasis::{
    CellRef, Element, NameRef, NameTables, OasisStream, OasisStreamWriter, ReadOptions, StreamItem,
    StreamWriteOptions, outline_of, probe, read_strict_tables,
};

/// Cells read per input, and items per cell and per input; they keep one input from running long.
const MAX_CELLS: usize = 64;
const MAX_CELL_ITEMS: usize = 20_000;
const MAX_ITEMS: usize = 100_000;

/// What `rewrite` does to an element before writing it: numbered names become strings.
fn resolve(el: &mut Element, tables: &NameTables, at: u64) -> Option<()> {
    match el {
        Element::Placement(p) if matches!(p.cell, NameRef::Number(_)) => {
            p.cell = NameRef::Name(tables.cell_name(&p.cell, at).ok()?);
        }
        Element::Text(t) if matches!(t.string, NameRef::Number(_)) => {
            t.string = NameRef::Name(tables.text_string(&t.string, at).ok()?);
        }
        _ => {}
    }
    for p in el.properties_mut() {
        *p = tables.resolve_property(p, at).ok()?;
    }
    Some(())
}

// The strict-mode random-access path that `info`, `rewrite` and `index` take on an untrusted
// file: START and END, the tables from their offsets, each cell from its S_CELL_OFFSET, and the
// elements out through the outline and the streaming OASIS writer. Everything may fail; nothing
// may panic or run away.
fuzz_target!(|data: &[u8]| {
    // Small caps keep an inflation bomb cheap to reject; see the oasis_stream target.
    #[allow(clippy::needless_update)]
    let read = ReadOptions {
        max_inflated_bytes: 4 << 20,
        inflate_base: 256 << 10,
        max_inflation_ratio: 64,
        max_record_bytes: 4 << 20,
        max_model_bytes: 8 << 20,
        verify_validation: false,
        ..Default::default()
    };
    let Ok(features) = probe(data, &read) else {
        return;
    };
    let Ok(tables) = read_strict_tables(data, &features, &read) else {
        return;
    };
    let Ok(cells) = tables.cell_offsets() else {
        return;
    };
    let Ok(mut writer) = OasisStreamWriter::new(
        sink(),
        "1.0",
        features.unit.max(1.0),
        StreamWriteOptions::default(),
    ) else {
        return;
    };
    let mut items = 0usize;
    for (name, offset) in cells.iter().take(MAX_CELLS) {
        let Some(offset) = *offset else {
            continue;
        };
        let Ok(mut stream) = OasisStream::cell_at_named(data, offset, name, &tables, &read) else {
            continue;
        };
        if writer.begin_cell(name, &[]).is_err() {
            return;
        }
        for _ in 0..MAX_CELL_ITEMS {
            items += 1;
            if items > MAX_ITEMS {
                return;
            }
            let at = stream.offset();
            match stream.next() {
                Ok(Some(StreamItem::Element(mut el))) => {
                    if resolve(&mut el, &tables, at).is_none() {
                        break;
                    }
                    let _ = outline_of(&el, 64);
                    if writer.element(&el).is_err() {
                        return;
                    }
                }
                Ok(Some(StreamItem::CellProperty(p))) => {
                    let Ok(p) = tables.resolve_property(&p, at) else {
                        break;
                    };
                    if writer.cell_property(&p).is_err() {
                        return;
                    }
                }
                Ok(Some(StreamItem::CellStart { cell, offset })) => {
                    if let CellRef::Number(n) = cell {
                        let _ = tables.cell_name(&NameRef::Number(n), offset);
                    }
                }
                Ok(Some(StreamItem::CellEnd { .. })) | Ok(Some(StreamItem::End { .. })) => break,
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        if writer.end_cell().is_err() {
            return;
        }
    }
    let _ = writer.finish();
});
