// SPDX-License-Identifier: MIT OR Apache-2.0
//! File to file: operations that read one or more layouts and write a new one.
//!
//! Nothing here changes a file in place, keeps a session or has anything to undo. Every operation
//! streams its output cell by cell through one [`writer::OutputWriter`], so the memory it takes is
//! set by the largest cell and not by the layout, and every output is written to a temporary file
//! beside its path and renamed over it only when it is whole ([`writer::write_output`]).
//!
//! - [`clip`]: the part of a layout inside a box.
//! - [`copy`]: whole cells copied, some layers left out, which is what `filter` is.
//! - [`rewrite`]: a GDSII or OASIS file streamed into strict-mode OASIS.
//! - [`recipe`] and [`apply`]: a list of operations over one or more inputs, written as JSON so a
//!   command line, a script and a replayed session say the same thing.
//!
//! The command line, Python and C are callers of these and hold none of the work.
pub mod apply;
pub mod clip;
pub mod copy;
pub mod recipe;
pub mod rewrite;
pub mod writer;

use std::fmt;

use crate::error::{ErrorCode, IndexError, Limit, gds_code, gds_limit, oasis_code, oasis_limit};

/// Why a file-to-file operation failed: a code from the one table every surface answers from, the
/// message a person reads and, where the failure is a limit, the limit as numbers.
#[derive(Debug)]
pub struct OpError {
    /// The machine code, which decides the exit class.
    pub code: ErrorCode,
    /// What went wrong, for a person.
    pub message: String,
    /// The limit the failure hit, when it is one.
    pub limit: Option<Limit>,
}

impl OpError {
    /// A failure with `code` and `message`.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> OpError {
        OpError {
            code,
            message: message.into(),
            limit: None,
        }
    }

    /// The request is wrong: an argument, or something it names.
    pub fn usage(message: impl Into<String>) -> OpError {
        OpError::new(ErrorCode::InvalidArgument, message)
    }

    /// The input could not be read, or holds what the output cannot.
    pub fn input(message: impl Into<String>) -> OpError {
        OpError::new(ErrorCode::InvalidInput, message)
    }

    /// The file system failed.
    pub fn io(message: impl Into<String>) -> OpError {
        OpError::new(ErrorCode::Io, message)
    }

    /// The same failure with `prefix` in front of its message.
    pub fn at(mut self, prefix: impl fmt::Display) -> OpError {
        self.message = format!("{prefix}: {}", self.message);
        self
    }
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OpError {}

impl From<IndexError> for OpError {
    fn from(e: IndexError) -> OpError {
        OpError {
            code: e.code(),
            message: e.to_string(),
            limit: e.limit(),
        }
    }
}

/// Converts an index error, naming `path` when it is the file system that failed.
pub fn index_err(path: &std::path::Path) -> impl Fn(IndexError) -> OpError + '_ {
    move |e| match e {
        IndexError::Io(io) => OpError::io(format!("{}: {io}", path.display())),
        other => other.into(),
    }
}

impl From<rectilis_gds::GdsError> for OpError {
    fn from(e: rectilis_gds::GdsError) -> OpError {
        OpError {
            code: gds_code(&e),
            message: e.to_string(),
            limit: gds_limit(&e),
        }
    }
}

impl From<rectilis_oasis::OasisError> for OpError {
    fn from(e: rectilis_oasis::OasisError) -> OpError {
        OpError {
            code: oasis_code(&e),
            message: e.to_string(),
            limit: oasis_limit(&e),
        }
    }
}

impl From<std::io::Error> for OpError {
    fn from(e: std::io::Error) -> OpError {
        OpError::io(e.to_string())
    }
}
