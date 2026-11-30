// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::error::IndexError;

/// Appends `v` as an unsigned varint: seven bits a byte, low group first, the high bit
/// saying another byte follows.
pub fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Appends `v` as a signed varint, zigzagged so that a small negative number is as short
/// as a small positive one.
pub fn put_svarint(out: &mut Vec<u8>, v: i64) {
    put_uvarint(out, ((v << 1) ^ (v >> 63)) as u64);
}

/// The encoded length of `v` as a varint.
pub fn uvarint_len(v: u64) -> usize {
    (64 - (v | 1).leading_zeros() as usize).div_ceil(7)
}

/// Bounded reads over a byte slice; every overrun is `Corrupt`.
pub struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    /// A reader at the start of `data`.
    pub fn new(data: &'a [u8]) -> ByteReader<'a> {
        ByteReader { data, pos: 0 }
    }

    /// How many bytes are left.
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    /// How far the reader has come, which is what an error reports.
    pub fn offset(&self) -> u64 {
        self.pos as u64
    }

    /// A [`IndexError::Corrupt`] naming `what` at the current offset.
    pub fn corrupt(&self, what: &'static str) -> IndexError {
        IndexError::Corrupt {
            what,
            offset: self.offset(),
        }
    }

    /// The next unsigned varint. An overlong encoding and one that does not end are both
    /// `Corrupt` rather than a value.
    pub fn uvarint(&mut self) -> Result<u64, IndexError> {
        let mut v = 0u64;
        for i in 0..10 {
            let Some(&b) = self.data.get(self.pos) else {
                return Err(self.corrupt("varint past end of data"));
            };
            self.pos += 1;
            let bits = u64::from(b & 0x7f);
            if i == 9 && bits > 1 {
                return Err(self.corrupt("varint overflows 64 bits"));
            }
            v |= bits << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(self.corrupt("varint too long"))
    }

    /// The next signed varint.
    pub fn svarint(&mut self) -> Result<i64, IndexError> {
        let u = self.uvarint()?;
        Ok(((u >> 1) as i64) ^ -((u & 1) as i64))
    }

    /// The next `n` bytes.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], IndexError> {
        if n > self.remaining() {
            return Err(self.corrupt("read past end of data"));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    /// The next eight bytes as a little-endian `f64`.
    pub fn f64(&mut self) -> Result<f64, IndexError> {
        let b = self.bytes(8)?;
        Ok(f64::from_le_bytes(b.try_into().expect("8 bytes")))
    }

    /// The next byte.
    pub fn u8(&mut self) -> Result<u8, IndexError> {
        Ok(self.bytes(1)?[0])
    }

    /// A count of items each at least one byte long: accepted only when the stream could hold
    /// that many, so it can size nothing larger than the data itself.
    pub fn count(&mut self) -> Result<usize, IndexError> {
        let n = self.uvarint()?;
        if n > self.remaining() as u64 {
            return Err(self.corrupt("count exceeds remaining bytes"));
        }
        Ok(n as usize)
    }
}
