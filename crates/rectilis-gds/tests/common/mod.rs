// SPDX-License-Identifier: MIT OR Apache-2.0
#![allow(dead_code)]

/// Builds one raw GDSII record.
pub fn rec(rtype: u8, dtype: u8, data: &[u8]) -> Vec<u8> {
    let mut v = ((data.len() + 4) as u16).to_be_bytes().to_vec();
    v.push(rtype);
    v.push(dtype);
    v.extend_from_slice(data);
    v
}

pub fn i16s(rtype: u8, vals: &[i16]) -> Vec<u8> {
    let d: Vec<u8> = vals.iter().flat_map(|v| v.to_be_bytes()).collect();
    rec(rtype, 2, &d)
}

pub fn i32s(rtype: u8, vals: &[i32]) -> Vec<u8> {
    let d: Vec<u8> = vals.iter().flat_map(|v| v.to_be_bytes()).collect();
    rec(rtype, 3, &d)
}

pub fn real8(rtype: u8, vals: &[f64]) -> Vec<u8> {
    let d: Vec<u8> = vals
        .iter()
        .flat_map(|v| rectilis_gds::encode_real8(*v))
        .collect();
    rec(rtype, 5, &d)
}

pub fn ascii(rtype: u8, s: &str) -> Vec<u8> {
    let mut d = s.as_bytes().to_vec();
    if d.len() % 2 == 1 {
        d.push(0);
    }
    rec(rtype, 6, &d)
}

pub fn nodata(rtype: u8) -> Vec<u8> {
    rec(rtype, 0, &[])
}

pub fn xy(pts: &[(i32, i32)]) -> Vec<u8> {
    let flat: Vec<i32> = pts.iter().flat_map(|&(x, y)| [x, y]).collect();
    i32s(0x10, &flat)
}

/// HEADER, BGNLIB, LIBNAME "TEST", UNITS.
pub fn lib_head() -> Vec<u8> {
    let mut b = i16s(0x00, &[600]);
    b.extend(i16s(0x01, &[0; 12]));
    b.extend(ascii(0x02, "TEST"));
    b.extend(real8(0x03, &[0.001, 1e-9]));
    b
}

/// Wraps element records in a library with one structure "TOP".
pub fn lib_with(elements: &[Vec<u8>]) -> Vec<u8> {
    let mut b = lib_head();
    b.extend(i16s(0x05, &[0; 12]));
    b.extend(ascii(0x06, "TOP"));
    for e in elements {
        b.extend_from_slice(e);
    }
    b.extend(nodata(0x07));
    b.extend(nodata(0x04));
    b
}

pub fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}
