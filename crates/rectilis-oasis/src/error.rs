// SPDX-License-Identifier: MIT OR Apache-2.0

/// Result alias for OASIS reading.
pub type Result<T> = std::result::Result<T, OasisError>;

/// Errors from reading an OASIS stream.
///
/// Every `offset` is a byte offset into the file. For data inside a CBLOCK it is the offset of
/// the CBLOCK record. Each variant says which byte it points at.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OasisError {
    /// Input ends before a value is complete. `offset` is the first byte that is missing, which
    /// is the end of the input.
    #[error("truncated input at offset {offset}")]
    Truncated {
        /// Where in the input, as this variant's description says.
        offset: u64,
    },
    /// An integer needs more than 64 bits. `offset` is the first byte of that integer.
    #[error("integer does not fit 64 bits at offset {offset}")]
    IntegerOverflow {
        /// Where in the input, as this variant's description says.
        offset: u64,
    },
    /// A value is outside what the format allows. `offset` is the first byte of that value,
    /// except for string characters, where it is the offending character. Conversion to GDSII
    /// reports offset 0, including for a circle radius above 2^53.
    #[error("invalid {what} at offset {offset}")]
    InvalidValue {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// Which value is not allowed.
        what: &'static str,
    },
    /// The file does not start with the OASIS magic bytes. No offset: it is always offset 0.
    #[error("missing OASIS magic bytes")]
    BadMagic,
    /// A record id the reader does not know. `offset` is the start of that record.
    #[error("unknown record id {id} at offset {offset}")]
    UnknownRecord {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The record id the file carries.
        id: u64,
    },
    /// A record relies on a modal variable that has not been set. `offset` is the start of that
    /// record.
    #[error("modal variable {variable} unset at offset {offset}")]
    ModalUnset {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The modal variable that was never set.
        variable: &'static str,
    },
    /// A reference number has no entry in its table. `offset` is the start of the referring
    /// record.
    #[error("unknown {table} reference {number} at offset {offset}")]
    UnknownReference {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// Which name table was looked in.
        table: &'static str,
        /// The reference number that has no entry.
        number: u64,
    },
    /// A table entry is defined twice with different content. `offset` is the start of the
    /// second definition.
    #[error("conflicting {table} definition at offset {offset}")]
    ConflictingName {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// Which name table holds the two definitions.
        table: &'static str,
    },
    /// A table mixes explicit and implicit numbering. `offset` is the start of the record that
    /// mixes them.
    #[error("mixed {table} numbering at offset {offset}")]
    MixedNumbering {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// Which name table mixes the two.
        table: &'static str,
    },
    /// A CBLOCK declares an uncompressed size above the allowed bound. `offset` is the start of
    /// the CBLOCK record.
    #[error("CBLOCK at offset {offset} declares {declared} uncompressed bytes, over the limit")]
    CblockTooLarge {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The uncompressed size the CBLOCK declares.
        declared: u64,
    },
    /// A CBLOCK inflates to a different size than declared. `offset` is the start of the CBLOCK
    /// record.
    #[error("CBLOCK at offset {offset} declares {declared} bytes but inflates to {actual}")]
    CblockLength {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The uncompressed size the CBLOCK declares.
        declared: u64,
        /// The size it actually inflates to.
        actual: u64,
    },
    /// A gzip-wrapped file inflates to more than `max_inflated_bytes`. No offset.
    #[error("gzip data inflates to more than the limit of {limit} bytes")]
    GzipTooLarge {
        /// The limit that was passed.
        limit: u64,
    },
    /// One record inside a CBLOCK spans more than `ReadOptions::max_record_bytes`, so the
    /// inflate window cannot hold it. `offset` is the start of the CBLOCK record; `limit` is
    /// `max_record_bytes`.
    #[error("a record in the CBLOCK at offset {offset} spans more than the limit of {limit} bytes")]
    RecordTooLarge {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The limit that was passed.
        limit: u64,
    },
    /// A CBLOCK appears inside a CBLOCK. `offset` is the start of the outer CBLOCK record.
    #[error("nested CBLOCK at offset {offset}")]
    NestedCblock {
        /// Where in the input, as this variant's description says.
        offset: u64,
    },
    /// A stored checksum differs from the computed one. No offset.
    #[error("validation mismatch: expected {expected:#010x}, computed {actual:#010x}")]
    Validation {
        /// The checksum the file stores.
        expected: u32,
        /// The checksum computed over what was read.
        actual: u32,
    },
    /// The input holds more elements than the configured limit. No offset.
    #[error("more than the limit of {limit} elements")]
    TooManyElements {
        /// The limit that was passed.
        limit: u64,
    },
    /// The parsed model would exceed its memory budget, `ReadOptions::max_model_bytes` plus
    /// `model_bytes_per_input_byte` per raw input byte (before any inflation). `offset` is the
    /// start of the record that went over, or of the record that refers to the name being
    /// resolved; `limit` is the budget.
    #[error("parsed model exceeds the limit of {limit} bytes at offset {offset}")]
    ModelTooLarge {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The limit that was passed.
        limit: u64,
    },
    /// Conversion would emit more than the configured number of vertices. No offset.
    #[error("more than the limit of {limit} vertices")]
    TooManyPoints {
        /// The limit that was passed.
        limit: u64,
    },
    /// Conversion would copy more than the configured number of text and cell-name bytes into
    /// repeated elements. No offset.
    #[error("more than the limit of {limit} string bytes")]
    TooManyBytes {
        /// The limit that was passed.
        limit: u64,
    },
    /// A layer, datatype or texttype number is too large for the target model. Conversion has no
    /// stream position, so it always reports `offset` 0.
    #[error("layer or datatype number {value} out of range at offset {offset}")]
    LayerOutOfRange {
        /// Where in the input, as this variant's description says.
        offset: u64,
        /// The number that does not fit.
        value: u64,
    },
    /// Random access was asked of a gzip-wrapped file, which has to be inflated whole first.
    /// No offset.
    #[error("a gzip-wrapped file cannot be read at an offset")]
    NoRandomAccess,
    /// The name tables were asked of a file that is not in strict mode (§13.8). No offset.
    #[error("the file is not in strict mode")]
    NotStrict,
    /// A cell name that the layout does not define. No offset.
    #[error("unknown cell {0:?}")]
    UnknownCell(String),
}

impl OasisError {
    /// The limit this failure passed, by a stable name and the value it had, or `None` when the
    /// input is malformed instead. Answered here, where the match need not end in `_`, so that a
    /// variant cannot be added without being called one or the other.
    pub fn limit(&self) -> Option<(&'static str, u64)> {
        match self {
            OasisError::GzipTooLarge { limit } => Some(("inflated_bytes", *limit)),
            OasisError::RecordTooLarge { limit, .. } => Some(("record_bytes", *limit)),
            OasisError::TooManyElements { limit } => Some(("elements", *limit)),
            OasisError::ModelTooLarge { limit, .. } => Some(("model_bytes", *limit)),
            OasisError::TooManyPoints { limit } => Some(("vertices", *limit)),
            OasisError::TooManyBytes { limit } => Some(("string_bytes", *limit)),
            // Also what a CBLOCK that claims more than its compressed bytes could inflate to
            // gets, and it carries no limit to give.
            OasisError::CblockTooLarge { .. } => None,
            OasisError::Truncated { .. }
            | OasisError::IntegerOverflow { .. }
            | OasisError::InvalidValue { .. }
            | OasisError::BadMagic
            | OasisError::UnknownRecord { .. }
            | OasisError::ModalUnset { .. }
            | OasisError::UnknownReference { .. }
            | OasisError::ConflictingName { .. }
            | OasisError::MixedNumbering { .. }
            | OasisError::CblockLength { .. }
            | OasisError::NestedCblock { .. }
            | OasisError::Validation { .. }
            | OasisError::LayerOutOfRange { .. }
            | OasisError::NoRandomAccess
            | OasisError::NotStrict
            | OasisError::UnknownCell(_) => None,
        }
    }
}
