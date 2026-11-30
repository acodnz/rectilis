// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::error::{OasisError, Result};

/// A forward-only reader over a byte slice, decoding the primitive data constructs of
/// the OASIS draft (§7). `base_offset` is the file offset of the first byte, so errors carry
/// file offsets even when the slice is a sub-range.
#[derive(Debug, Clone)]
pub struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
    base: u64,
    /// When set, every reported offset is `base` (data inside a CBLOCK reports the CBLOCK's
    /// own offset).
    pinned: bool,
}

impl<'a> Cursor<'a> {
    /// A cursor over `bytes`, whose first byte is at `base_offset` in the file. Every error
    /// this cursor raises counts from there, so a cursor over an inflated CBLOCK still
    /// reports offsets a reader can find in the file.
    pub fn new(bytes: &'a [u8], base_offset: u64) -> Self {
        Self {
            data: bytes,
            pos: 0,
            base: base_offset,
            pinned: false,
        }
    }

    /// A cursor whose reported offset is always `offset`, however far it reads. Used for the
    /// inflated contents of a CBLOCK, where errors point at the CBLOCK record.
    pub fn pinned(bytes: &'a [u8], offset: u64) -> Self {
        Self {
            pinned: true,
            ..Self::new(bytes, offset)
        }
    }

    /// Bytes consumed so far, counted from the start of the slice this cursor was made over.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// File offset of the next byte to read.
    pub fn offset(&self) -> u64 {
        if self.pinned {
            self.base
        } else {
            self.base + self.pos as u64
        }
    }

    /// Whether everything has been read.
    pub fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn truncated(&self) -> OasisError {
        OasisError::Truncated {
            offset: if self.pinned {
                self.base
            } else {
                self.base + self.data.len() as u64
            },
        }
    }

    /// The next byte.
    pub fn u8(&mut self) -> Result<u8> {
        let b = *self.data.get(self.pos).ok_or_else(|| self.truncated())?;
        self.pos += 1;
        Ok(b)
    }

    /// Takes `n` bytes. Checked against the remaining input before slicing, so a huge
    /// declared length costs nothing.
    pub fn bytes(&mut self, n: u64) -> Result<&'a [u8]> {
        let remaining = (self.data.len() - self.pos) as u64;
        if n > remaining {
            return Err(self.truncated());
        }
        let n = n as usize;
        let out = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    /// Unsigned integer (§7.2.1). Redundant high zero bytes are accepted; a value needing more
    /// than 64 bits is `IntegerOverflow` at the first byte of the integer.
    pub fn uint(&mut self) -> Result<u64> {
        let start = self.offset();
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let b = self.u8()?;
            let payload = u64::from(b & 0x7F);
            if shift >= 64 {
                if payload != 0 {
                    return Err(OasisError::IntegerOverflow { offset: start });
                }
            } else {
                if shift > 0 && payload >> (64 - shift) != 0 {
                    return Err(OasisError::IntegerOverflow { offset: start });
                }
                value |= payload << shift;
            }
            if b & 0x80 == 0 {
                return Ok(value);
            }
            shift = shift.saturating_add(7);
        }
    }

    /// Signed integer (§7.2.2): sign in bit 0, magnitude in the remaining bits. The magnitude
    /// therefore has at most 63 bits.
    pub fn sint(&mut self) -> Result<i64> {
        let raw = self.uint()?;
        let magnitude = (raw >> 1) as i64;
        Ok(if raw & 1 == 1 { -magnitude } else { magnitude })
    }

    /// Bytes left to read.
    pub fn remaining(&self) -> u64 {
        (self.data.len() - self.pos) as u64
    }

    /// Real number (§7.3), all eight types.
    pub fn real(&mut self) -> Result<f64> {
        let start = self.offset();
        let kind = self.uint()?;
        self.real_body(kind, start)
    }

    /// The body of a real whose type number has already been read (property values 0-7 use
    /// the real type as their own type, §7.8.1). `start` is the offset of the type number.
    pub(crate) fn real_body(&mut self, kind: u64, start: u64) -> Result<f64> {
        let denominator_error = OasisError::InvalidValue {
            offset: start,
            what: "real denominator",
        };
        Ok(match kind {
            0 => self.uint()? as f64,
            1 => -(self.uint()? as f64),
            2 | 3 => {
                let d = self.uint()?;
                if d == 0 {
                    return Err(denominator_error);
                }
                let v = 1.0 / d as f64;
                if kind == 3 { -v } else { v }
            }
            4 | 5 => {
                let n = self.uint()?;
                let d = self.uint()?;
                if d == 0 {
                    return Err(denominator_error);
                }
                let v = n as f64 / d as f64;
                if kind == 5 { -v } else { v }
            }
            6 => {
                let b = self.bytes(4)?;
                f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            }
            7 => {
                let b = self.bytes(8)?;
                f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
            }
            _ => {
                return Err(OasisError::InvalidValue {
                    offset: start,
                    what: "real type",
                });
            }
        })
    }

    /// Binary string (§7.4.1): any bytes.
    pub fn bstring(&mut self) -> Result<&'a [u8]> {
        let len = self.uint()?;
        self.bytes(len)
    }

    /// ASCII string (§7.4.1): bytes 0x20 to 0x7E.
    pub fn astring(&mut self) -> Result<String> {
        self.text(0x20, false, "a-string character")
    }

    /// Name string (§7.4.1): bytes 0x21 to 0x7E, at least one.
    pub fn nstring(&mut self) -> Result<String> {
        self.text(0x21, true, "n-string character")
    }

    fn text(&mut self, min: u8, non_empty: bool, what: &'static str) -> Result<String> {
        let start = self.offset();
        let len = self.uint()?;
        if non_empty && len == 0 {
            return Err(OasisError::InvalidValue {
                offset: start,
                what: "empty n-string",
            });
        }
        let body_offset = self.offset();
        let body = self.bytes(len)?;
        let pinned = self.pinned;
        if let Some(i) = body.iter().position(|&b| b < min || b > 0x7E) {
            return Err(OasisError::InvalidValue {
                offset: if pinned {
                    body_offset
                } else {
                    body_offset + i as u64
                },
                what,
            });
        }
        // Every byte is printable ASCII, so this is valid UTF-8.
        Ok(body.iter().map(|&b| char::from(b)).collect())
    }

    /// 1-delta (§7.5.2): a signed integer along x when `horizontal`, else along y.
    pub fn delta1(&mut self, horizontal: bool) -> Result<(i64, i64)> {
        let v = self.sint()?;
        Ok(if horizontal { (v, 0) } else { (0, v) })
    }

    /// 2-delta (§7.5.3): east, north, west, south in bits 0-1.
    pub fn delta2(&mut self) -> Result<(i64, i64)> {
        let raw = self.uint()?;
        let m = (raw >> 2) as i64;
        Ok(match raw & 3 {
            0 => (m, 0),
            1 => (0, m),
            2 => (-m, 0),
            _ => (0, -m),
        })
    }

    /// 3-delta (§7.5.4): eight directions in bits 0-2.
    pub fn delta3(&mut self) -> Result<(i64, i64)> {
        let raw = self.uint()?;
        Ok(octangular(raw & 7, (raw >> 3) as i64))
    }

    /// g-delta (§7.5.5): form 1 (bit 0 clear) is a 3-delta-like value with direction in
    /// bits 1-3; form 2 is a pair of unsigned integers carrying signed x and y magnitudes.
    pub fn gdelta(&mut self) -> Result<(i64, i64)> {
        let first = self.uint()?;
        if first & 1 == 0 {
            return Ok(octangular((first >> 1) & 7, (first >> 4) as i64));
        }
        let mx = (first >> 2) as i64;
        let x = if first & 2 != 0 { -mx } else { mx };
        let second = self.uint()?;
        let my = (second >> 1) as i64;
        let y = if second & 1 != 0 { -my } else { my };
        Ok((x, y))
    }
}

/// Direction codes shared by 3-deltas and form 1 g-deltas: east, north, west, south, then
/// northeast, northwest, southwest, southeast, the diagonals by projection magnitude.
fn octangular(dir: u64, m: i64) -> (i64, i64) {
    match dir {
        0 => (m, 0),
        1 => (0, m),
        2 => (-m, 0),
        3 => (0, -m),
        4 => (m, m),
        5 => (-m, m),
        6 => (-m, -m),
        _ => (m, -m),
    }
}
