// SPDX-License-Identifier: MIT OR Apache-2.0
//! JSON rendering of a flattened layout, for comparison against an external oracle.

use serde_json::{Value, json};

use crate::{FlatLayout, Library};

/// Renders `flat` as
/// `{"meters_per_dbu", "top", "layers": [{"layer", "datatype", "polygons": [[[x, y], ...]]}],
/// "texts": [{"layer", "texttype", "string", "x", "y"}]}`, layers in ascending
/// `(layer, datatype)` order.
pub fn flat_to_json(lib: &Library, top: &str, flat: &FlatLayout) -> Value {
    let layers: Vec<Value> = flat
        .shapes
        .iter()
        .map(|(&(layer, datatype), polys)| {
            let polygons: Vec<Value> = polys
                .iter()
                .map(|p| Value::from_iter(p.points.iter().map(|q| json!([q.x, q.y]))))
                .collect();
            json!({ "layer": layer, "datatype": datatype, "polygons": polygons })
        })
        .collect();
    let texts: Vec<Value> = flat
        .texts
        .iter()
        .map(|t| {
            json!({
                "layer": t.layer,
                "texttype": t.texttype,
                "string": t.string,
                "x": t.origin.x,
                "y": t.origin.y,
            })
        })
        .collect();
    json!({
        "meters_per_dbu": lib.meters_per_dbu,
        "top": top,
        "layers": layers,
        "texts": texts,
    })
}
