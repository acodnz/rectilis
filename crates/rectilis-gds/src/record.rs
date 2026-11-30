// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::error::GdsError;
use crate::real8::decode_real8;

/// GDSII record types (Calma GDS II Stream Format Manual).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordType {
    /// HEADER: the stream format version.
    Header,
    /// BGNLIB: the library's last-modification and last-access times, and the start of it.
    BgnLib,
    /// LIBNAME: the library's name.
    LibName,
    /// UNITS: user units per database unit, then metres per database unit.
    Units,
    /// ENDLIB: the end of the library.
    EndLib,
    /// BGNSTR: a structure's creation and modification times, and the start of it.
    BgnStr,
    /// STRNAME: a structure's name.
    StrName,
    /// ENDSTR: the end of a structure.
    EndStr,
    /// BOUNDARY: opens a filled polygon.
    Boundary,
    /// PATH: opens a centreline with a width.
    Path,
    /// SREF: opens one instance of another structure.
    Sref,
    /// AREF: opens an array of instances of another structure.
    Aref,
    /// TEXT: opens a label.
    Text,
    /// LAYER: the element's layer number.
    Layer,
    /// DATATYPE: the element's datatype number.
    Datatype,
    /// WIDTH: a path's width in database units; a negative width is absolute.
    Width,
    /// XY: the element's coordinates.
    Xy,
    /// ENDEL: the end of an element.
    EndEl,
    /// SNAME: the structure an SREF or AREF places.
    SName,
    /// COLROW: an AREF's column and row counts.
    ColRow,
    /// NODE: opens an electrical node.
    Node,
    /// TEXTTYPE: a label's texttype number.
    TextType,
    /// PRESENTATION: a label's font and its horizontal and vertical justification.
    Presentation,
    /// STRING: a label's text.
    String,
    /// STRANS: reflection about the x axis, and whether the magnification and the angle
    /// that follow are absolute.
    Strans,
    /// MAG: a magnification factor.
    Mag,
    /// ANGLE: a counter-clockwise rotation, in degrees.
    Angle,
    /// REFLIBS: the names of the libraries this one refers to.
    RefLibs,
    /// FONTS: the names of the font definition files.
    Fonts,
    /// PATHTYPE: how a path's ends are drawn.
    PathType,
    /// GENERATIONS: how many generations of the library to keep.
    Generations,
    /// ATTRTABLE: the name of the attribute definition file.
    AttrTable,
    /// ELFLAGS: the element's template and external-data flags.
    ElFlags,
    /// NODETYPE: a node's nodetype number.
    NodeType,
    /// PROPATTR: a property's attribute number.
    PropAttr,
    /// PROPVALUE: a property's value.
    PropValue,
    /// BOX: opens a box.
    Box,
    /// BOXTYPE: a box's boxtype number.
    BoxType,
    /// PLEX: the number the elements of one plex share.
    Plex,
    /// BGNEXTN: a custom extension of a path's first end, for pathtype 4.
    BgnExtn,
    /// ENDEXTN: a custom extension of a path's last end, for pathtype 4.
    EndExtn,
    /// Any other record code, kept as it was read so a reader can skip the record
    /// without knowing what it is.
    Other(u8),
}

impl RecordType {
    /// The record a code stands for. A code this reader does not name becomes
    /// [`RecordType::Other`] rather than an error, since skipping an unknown record is
    /// what the format asks of a reader.
    pub fn from_u8(b: u8) -> Self {
        use RecordType::*;
        match b {
            0x00 => Header,
            0x01 => BgnLib,
            0x02 => LibName,
            0x03 => Units,
            0x04 => EndLib,
            0x05 => BgnStr,
            0x06 => StrName,
            0x07 => EndStr,
            0x08 => Boundary,
            0x09 => Path,
            0x0A => Sref,
            0x0B => Aref,
            0x0C => Text,
            0x0D => Layer,
            0x0E => Datatype,
            0x0F => Width,
            0x10 => Xy,
            0x11 => EndEl,
            0x12 => SName,
            0x13 => ColRow,
            0x15 => Node,
            0x16 => TextType,
            0x17 => Presentation,
            0x19 => String,
            0x1A => Strans,
            0x1B => Mag,
            0x1C => Angle,
            0x1F => RefLibs,
            0x20 => Fonts,
            0x21 => PathType,
            0x22 => Generations,
            0x23 => AttrTable,
            0x26 => ElFlags,
            0x2A => NodeType,
            0x2B => PropAttr,
            0x2C => PropValue,
            0x2D => Box,
            0x2E => BoxType,
            0x2F => Plex,
            0x30 => BgnExtn,
            0x31 => EndExtn,
            other => Other(other),
        }
    }

    /// Inverse of [`RecordType::from_u8`]: the record type byte as written to a stream.
    pub fn to_u8(self) -> u8 {
        use RecordType::*;
        match self {
            Header => 0x00,
            BgnLib => 0x01,
            LibName => 0x02,
            Units => 0x03,
            EndLib => 0x04,
            BgnStr => 0x05,
            StrName => 0x06,
            EndStr => 0x07,
            Boundary => 0x08,
            Path => 0x09,
            Sref => 0x0A,
            Aref => 0x0B,
            Text => 0x0C,
            Layer => 0x0D,
            Datatype => 0x0E,
            Width => 0x0F,
            Xy => 0x10,
            EndEl => 0x11,
            SName => 0x12,
            ColRow => 0x13,
            Node => 0x15,
            TextType => 0x16,
            Presentation => 0x17,
            String => 0x19,
            Strans => 0x1A,
            Mag => 0x1B,
            Angle => 0x1C,
            RefLibs => 0x1F,
            Fonts => 0x20,
            PathType => 0x21,
            Generations => 0x22,
            AttrTable => 0x23,
            ElFlags => 0x26,
            NodeType => 0x2A,
            PropAttr => 0x2B,
            PropValue => 0x2C,
            Box => 0x2D,
            BoxType => 0x2E,
            Plex => 0x2F,
            BgnExtn => 0x30,
            EndExtn => 0x31,
            Other(b) => b,
        }
    }
}

/// GDSII record data types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataType {
    /// No payload: the record is a marker.
    NoData = 0,
    /// A two-byte bit field.
    BitArray = 1,
    /// Two-byte signed integers.
    Int16 = 2,
    /// Four-byte signed integers.
    Int32 = 3,
    /// Four-byte GDSII reals.
    Real4 = 4,
    /// Eight-byte GDSII reals.
    Real8 = 5,
    /// Text, padded to an even length.
    Ascii = 6,
}

impl DataType {
    fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            0 => Self::NoData,
            1 => Self::BitArray,
            2 => Self::Int16,
            3 => Self::Int32,
            4 => Self::Real4,
            5 => Self::Real8,
            6 => Self::Ascii,
            _ => return None,
        })
    }
}

/// One record, borrowing its payload from the input.
#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    /// Where the record starts in the input.
    pub offset: u64,
    /// Which record it is.
    pub rtype: RecordType,
    /// The data type the record declares for its payload.
    pub dtype: DataType,
    /// The payload, without the four-byte header.
    pub data: &'a [u8],
}

impl Record<'_> {
    fn expect(&self, dtype: DataType) -> Result<(), GdsError> {
        if self.dtype == dtype {
            Ok(())
        } else {
            Err(GdsError::BadDataType {
                offset: self.offset,
                record: self.rtype,
                found: self.dtype as u8,
            })
        }
    }

    fn invalid(&self, what: &'static str) -> GdsError {
        GdsError::InvalidValue {
            offset: self.offset,
            what,
        }
    }

    /// The payload as two-byte signed integers, or [`GdsError::BadDataType`] if the record
    /// does not declare that type.
    pub fn i16s(&self) -> Result<Vec<i16>, GdsError> {
        self.expect(DataType::Int16)?;
        let (chunks, rest) = self.data.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(self.invalid("int16 payload size is not a multiple of 2"));
        }
        Ok(chunks.iter().map(|c| i16::from_be_bytes(*c)).collect())
    }

    /// The same bytes as [`Record::i16s`] read unsigned, which is what a layer, datatype or
    /// texttype number wants: the format writes them in a signed field.
    pub fn u16s(&self) -> Result<Vec<u16>, GdsError> {
        Ok(self.i16s()?.into_iter().map(|v| v as u16).collect())
    }

    /// The payload as four-byte signed integers, or [`GdsError::BadDataType`] if the record
    /// does not declare that type.
    pub fn i32s(&self) -> Result<Vec<i32>, GdsError> {
        self.expect(DataType::Int32)?;
        let (chunks, rest) = self.data.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(self.invalid("int32 payload size is not a multiple of 4"));
        }
        Ok(chunks.iter().map(|c| i32::from_be_bytes(*c)).collect())
    }

    /// The payload as eight-byte GDSII reals, converted to `f64`.
    pub fn real8s(&self) -> Result<Vec<f64>, GdsError> {
        self.expect(DataType::Real8)?;
        let (chunks, rest) = self.data.as_chunks::<8>();
        if !rest.is_empty() {
            return Err(self.invalid("real8 payload size is not a multiple of 8"));
        }
        Ok(chunks.iter().map(|c| decode_real8(*c)).collect())
    }

    /// ASCII payload with trailing NUL padding removed, each remaining byte decoded as Latin-1
    /// (byte `0xNN` becomes `U+00NN`). This is lossless: distinct byte strings give distinct
    /// strings, and the writer encodes them back to the same bytes. Only trailing NULs are lost,
    /// since they cannot be told apart from padding.
    pub fn ascii(&self) -> Result<String, GdsError> {
        self.expect(DataType::Ascii)?;
        let end = self.data.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        Ok(self.data[..end].iter().map(|&b| char::from(b)).collect())
    }

    /// The payload as one two-byte bit field.
    pub fn bits(&self) -> Result<u16, GdsError> {
        self.expect(DataType::BitArray)?;
        match self.data {
            [a, b] => Ok(u16::from_be_bytes([*a, *b])),
            _ => Err(self.invalid("bit array payload is not 2 bytes")),
        }
    }
}

/// Iterator over the records of a GDSII byte stream. Yields `None` after the first error.
#[derive(Debug)]
pub struct RecordIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    done: bool,
}

/// Lexes `bytes` into records.
pub fn records(bytes: &[u8]) -> RecordIter<'_> {
    RecordIter {
        bytes,
        pos: 0,
        done: false,
    }
}

impl<'a> RecordIter<'a> {
    fn next_record(&mut self) -> Result<Option<Record<'a>>, GdsError> {
        let offset = self.pos as u64;
        let rest = &self.bytes[self.pos..];
        if rest.is_empty() {
            return Ok(None);
        }
        if rest.len() < 4 {
            return Err(GdsError::Truncated { offset });
        }
        let length = u16::from_be_bytes([rest[0], rest[1]]);
        if length < 4 || !length.is_multiple_of(2) {
            return Err(GdsError::BadRecordLength { offset, length });
        }
        let length_usize = usize::from(length);
        if length_usize > rest.len() {
            return Err(GdsError::Truncated { offset });
        }
        let rtype = RecordType::from_u8(rest[2]);
        let dtype = DataType::from_u8(rest[3]).ok_or(GdsError::BadDataType {
            offset,
            record: rtype,
            found: rest[3],
        })?;
        self.pos += length_usize;
        Ok(Some(Record {
            offset,
            rtype,
            dtype,
            data: &rest[4..length_usize],
        }))
    }
}

impl<'a> Iterator for RecordIter<'a> {
    type Item = Result<Record<'a>, GdsError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.next_record() {
            Ok(Some(r)) => Some(Ok(r)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}
