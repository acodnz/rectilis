// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis info`: what a layout file is, and what its index says, without building anything.
use std::path::Path;

use rectilis_index::Index;
use rectilis_index::format::SourceKind;
use rectilis_index::map::Mapped;
use rectilis_index::source::Source;
use rectilis_index::store::{Freshness, check, existing_index_path};
use serde_json::{Value, json};

use crate::args::{Global, InfoArgs};
use crate::cmd::{CliError, emit_warnings, index_err, index_for, index_options, io_err};

const GZIP_WARNING: &str = "gzip-wrapped: no random access; indexing inflates the whole file";

pub fn run(args: &InfoArgs, g: &Global) -> Result<Value, CliError> {
    let mapped = Mapped::open(&args.file).map_err(|e| io_err(&args.file, &e))?;
    let bytes = mapped.bytes();
    let read = index_options(g)?.effective_read();
    let mut warnings = Vec::new();
    let mut out = serde_json::Map::new();
    out.insert("bytes".to_string(), json!(bytes.len()));
    let source = Source::open(bytes, &read)?;
    match &source {
        Source::Gds { .. } => {
            let gzip = source.is_gzip();
            if gzip {
                warnings.push(GZIP_WARNING.to_string());
            }
            let header = source.gds_header()?.expect("a GDSII source");
            out.insert("format".to_string(), json!("gdsii"));
            out.insert("meters_per_dbu".to_string(), json!(header.meters_per_dbu));
            out.insert("library_name".to_string(), json!(header.name));
            out.insert("gzip".to_string(), json!(gzip));
            for k in ["version", "strict", "offsets_in_end", "validation_scheme"] {
                out.insert(k.to_string(), Value::Null);
            }
        }
        Source::Oasis { features, .. } => {
            if features.gzip {
                warnings.push(GZIP_WARNING.to_string());
            }
            out.insert("format".to_string(), json!("oasis"));
            out.insert("meters_per_dbu".to_string(), json!(1e-6 / features.unit));
            out.insert("version".to_string(), json!(features.version));
            out.insert("strict".to_string(), json!(features.strict));
            out.insert("gzip".to_string(), json!(features.gzip));
            out.insert("offsets_in_end".to_string(), json!(features.offsets_in_end));
            out.insert(
                "validation_scheme".to_string(),
                json!(features.validation_scheme),
            );
            out.insert("library_name".to_string(), Value::Null);
            let (properties, truncated) = file_properties(bytes, features, &read, &mut warnings);
            out.insert("properties".to_string(), properties);
            out.insert("properties_truncated".to_string(), json!(truncated));
        }
    }
    out.entry("properties").or_insert(Value::Null);
    out.entry("properties_truncated").or_insert(json!(false));
    out.insert("index".to_string(), index_state(&args.file, g)?);
    emit_warnings(g, &warnings);
    out.insert("warnings".to_string(), json!(warnings));
    Ok(Value::Object(out))
}

/// The most file properties `info` reads, and how far past START it looks for them. A hostile
/// file can repeat a PROPERTY record in one byte each (§31), so both are bounded.
const MAX_FILE_PROPERTIES: usize = 64;
const MAX_PROPERTY_BYTES: u64 = 1 << 20;

/// The reader's limits for this read, on top of the caps above. One model budget of 4 MiB with
/// no allowance per input byte is charged for the stream's items, the properties attached to a
/// name record, the values of one PROPERTY (its count is checked against the budget before
/// anything is allocated) and the name tables of a strict file. Inflation is capped at 2 MiB in
/// total with no allowance per input byte, so a CBLOCK declaring more is refused from its header.
/// Not bounded by these: a long run of PAD records after START is scanned linearly (no memory,
/// but time proportional to its length).
fn property_read_options(read: &rectilis_oasis::ReadOptions) -> rectilis_oasis::ReadOptions {
    rectilis_oasis::ReadOptions {
        max_model_bytes: 4 << 20,
        model_bytes_per_input_byte: 0,
        max_record_bytes: 1 << 20,
        max_inflated_bytes: 2 << 20,
        inflate_base: 2 << 20,
        max_inflation_ratio: 0,
        ..*read
    }
}

/// The file's own properties, those directly after START (§31.8), as `{ name, values }`, and
/// whether the list is incomplete: cut at [`MAX_FILE_PROPERTIES`] or [`MAX_PROPERTY_BYTES`], or
/// stopped by the reader's budget (with a warning; the properties read before that are kept, and
/// a name or string that could not be resolved shows as `ref N`).
///
/// In a strict file the names and strings are resolved through the PROPNAME and PROPSTRING tables
/// only (the other tables' offsets are zeroed, so the reader skips them), which keeps `info`
/// cheap on a file with millions of cells. In a non-strict file the tables may come after the
/// properties, so a name or string given by number is shown as `ref N` and is not resolved; a
/// consumer that looks for a property by name will not find one written that way. `null` for a
/// gzip-wrapped file (reading it would inflate it) or when the stream cannot be opened, with a
/// warning.
fn file_properties(
    bytes: &[u8],
    features: &rectilis_oasis::FileFeatures,
    read: &rectilis_oasis::ReadOptions,
    warnings: &mut Vec<String>,
) -> (Value, bool) {
    if features.gzip {
        return (Value::Null, false);
    }
    let read = property_read_options(read);
    let mut stream = match rectilis_oasis::OasisStream::open(bytes, &read) {
        Ok((stream, _)) => stream,
        Err(e) => {
            warnings.push(format!("file properties not read: {e}"));
            return (Value::Null, false);
        }
    };
    let mut found = Vec::new();
    let mut truncated = false;
    loop {
        match stream.next() {
            Ok(Some(rectilis_oasis::StreamItem::FileProperty(p))) => {
                if found.len() == MAX_FILE_PROPERTIES || stream.offset() > MAX_PROPERTY_BYTES {
                    truncated = true;
                    break;
                }
                found.push(p);
            }
            Ok(_) => break,
            Err(e) => {
                warnings.push(format!("file properties cut short: {e}"));
                truncated = true;
                break;
            }
        }
    }
    if features.strict && !found.is_empty() {
        let mut names_only = features.clone();
        if let Some(t) = &mut names_only.table_offsets {
            t.cellname.1 = 0;
            t.textstring.1 = 0;
            t.layername.1 = 0;
            t.xname.1 = 0;
        }
        match rectilis_oasis::read_strict_tables(bytes, &names_only, &read) {
            Ok(tables) => {
                for p in &mut found {
                    if let Ok(resolved) = tables.resolve_property(p, 0) {
                        *p = resolved;
                    }
                }
            }
            Err(e) => {
                warnings.push(format!("file property names not resolved: {e}"));
                truncated = true;
            }
        }
    }
    (
        Value::Array(found.iter().map(property_json).collect()),
        truncated,
    )
}

fn property_json(p: &rectilis_oasis::Property) -> Value {
    use rectilis_oasis::{NameRef, PropValue};
    let name = match &p.name {
        NameRef::Name(n) => n.clone(),
        NameRef::Number(n) => format!("ref {n}"),
    };
    let values: Vec<Value> = p
        .values
        .iter()
        .map(|v| match v {
            PropValue::Real(x) => json!(x),
            PropValue::UInt(x) => json!(x),
            PropValue::SInt(x) => json!(x),
            PropValue::AString(x) | PropValue::NString(x) => json!(x),
            PropValue::BString(x) => json!(format!("{} bytes", x.len())),
            PropValue::AStringRef(n) | PropValue::BStringRef(n) | PropValue::NStringRef(n) => {
                json!(format!("ref {n}"))
            }
        })
        .collect();
    json!({ "name": name, "standard": p.standard, "values": values })
}

/// `null` when there is no index file; otherwise its path and freshness, with the header's facts
/// when it is fresh.
fn index_state(source: &Path, g: &Global) -> Result<Value, CliError> {
    let found = existing_index_path(source, index_for(g, source)?.as_deref());
    let Some(path) = found.map_err(|e| index_err(source)(e.into()))? else {
        return Ok(Value::Null);
    };
    let (fresh, reason) = match check(&path, source) {
        Freshness::Missing => return Ok(Value::Null),
        Freshness::Fresh => (true, None),
        Freshness::Stale(why) => (false, Some(format!("Stale: {why}"))),
        Freshness::Corrupt(why) => (false, Some(format!("Corrupt: {why}"))),
        Freshness::WrongVersion(v) => (false, Some(format!("WrongVersion: {v}"))),
    };
    let mut out = json!({
        "path": path,
        "fresh": fresh,
        "reason": reason,
        "cells": null,
        "ghost_count": null,
        "instances": null,
        "tiled_cells": null,
        "cblock": null,
        "layer_names": null,
        "built_at": null,
        "tool_version": null,
    });
    if fresh {
        let index = Index::open(&path, source).map_err(index_err(source))?;
        let (mut ghosts, mut instances, mut tiled) = (0u64, 0u64, 0u64);
        for id in index.cells() {
            let c = index.cell(id)?;
            ghosts += u64::from(c.ghost);
            instances = instances.saturating_add(c.instance_count);
            tiled += u64::from(c.tiled);
        }
        let h = index.header();
        out["cells"] = json!(index.cell_count());
        out["ghost_count"] = json!(ghosts);
        out["instances"] = json!(instances);
        out["tiled_cells"] = json!(tiled);
        // GDSII has no CBLOCKs; the header flag is false there.
        out["cblock"] = json!(h.cblock && h.kind == SourceKind::Oasis);
        out["layer_names"] = json!(index.layer_names()?.len());
        out["built_at"] = json!(h.built_at);
        out["tool_version"] = json!(h.tool_version);
    }
    Ok(out)
}
