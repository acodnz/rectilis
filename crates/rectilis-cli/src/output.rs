// SPDX-License-Identifier: MIT OR Apache-2.0
//! The command line's side of its outputs: the layout writer and the staging of a layout output
//! live in [`rectilis_index::layout_ops::writer`], and this holds their errors as the command line
//! reports them, and [`Staged`], the temporary-file staging of every other output it writes.
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use rectilis_index::layout_ops::writer as core;
pub use rectilis_index::layout_ops::writer::{OutputKind, OutputWriter, temp_path};
use rectilis_index::outputs::{Kind, open_in_place, written_in_place};

use crate::cmd::CliError;

/// The usage error about an output path, before any work is done: a format the extension does
/// not name.
pub fn check_output(out: &Path) -> Result<(), CliError> {
    core::check_output(out).map_err(CliError::from)
}

/// [`core::refuse_write`]: the library's rules over an output, and `--overwrite` for a layout.
pub fn refuse_write(path: &Path, kind: Kind, overwrite: bool) -> Result<(), String> {
    core::refuse_write(path, kind, overwrite)
}

/// [`core::rename_into_place`], its failure as the command line reports one.
pub fn rename_into_place(
    tmp: &Path,
    path: &Path,
    kind: Kind,
    overwrite: bool,
) -> Result<(), CliError> {
    core::rename_into_place(tmp, path, kind, overwrite).map_err(CliError::from)
}

/// [`core::write_output`] for a body that fails as the command line does.
pub fn write_output<T>(
    out: &Path,
    overwrite: bool,
    meters_per_dbu: f64,
    user_units_per_dbu: f64,
    body: impl FnOnce(&mut OutputWriter) -> Result<T, CliError>,
) -> Result<T, CliError> {
    // The body's own error is kept whole, `detail` included, rather than passed through the
    // library's error and back.
    let mut failed: Option<CliError> = None;
    let done = core::write_output(out, overwrite, meters_per_dbu, user_units_per_dbu, |w| {
        body(w).map_err(|e| {
            let op = rectilis_index::layout_ops::OpError::new(e.code, e.message.clone());
            failed = Some(e);
            op
        })
    });
    done.map_err(|e| failed.take().unwrap_or_else(|| e.into()))
}

/// An error from a writer: a value the format cannot hold is a problem with the input, anything
/// else is I/O.
pub fn write_err(e: io::Error) -> CliError {
    core::write_err(e).into()
}

/// [`write_err`] with the written file's path in front of it, for a surface that writes one named
/// file and wants to say which. The judgement of kind is `write_err`'s and is not repeated here:
/// a value the format cannot hold is exit 2 wherever it is met, so `diff` and `clip` answer the
/// same refusal with the same code.
pub fn write_err_at(out: &Path, e: io::Error) -> CliError {
    write_err(e).at(out.display())
}

/// A file written through a temporary file beside it and renamed into place by
/// [`Staged::commit`], so the file at the path is only ever whole, and a reader that has the old
/// one mapped keeps its bytes: the rename replaces the folder's entry, never the old file's
/// inode. A link at the path is replaced too, and the file it named is left as it was: an output
/// is made new at the path given and never written into a file the caller did not name. A pipe or
/// a device, a link to one included, and a file reached through a descriptor such as
/// `/dev/stdout`, are written to as they are ([`written_in_place`]). Dropped without a commit, the
/// temporary file is removed and the path is untouched.
pub struct Staged {
    path: PathBuf,
    /// What the file holds, which the file at the path is asked again to hold at the rename.
    kind: Kind,
    /// The file renamed over the path, or `None` when the path is written in place.
    tmp: Option<PathBuf>,
    file: Option<BufWriter<File>>,
}

impl Staged {
    /// Creates the temporary file for an output of `kind` at `path`, or opens a pipe or a device
    /// there; a folder that cannot be written fails here, before any work.
    pub fn create(path: &Path, kind: Kind) -> Result<Staged, CliError> {
        if written_in_place(path) {
            let file = open_in_place(path)
                .map_err(|e| CliError::io(format!("{}: {e}", path.display())))?;
            return Ok(Staged {
                path: path.to_path_buf(),
                kind,
                tmp: None,
                file: Some(BufWriter::new(file)),
            });
        }
        let tmp = temp_path(path);
        let file = File::create(&tmp).map_err(|e| {
            CliError::io(format!(
                "{}: cannot create {}: {e}",
                path.display(),
                tmp.display()
            ))
        })?;
        Ok(Staged {
            path: path.to_path_buf(),
            kind,
            tmp: Some(tmp),
            file: Some(BufWriter::new(file)),
        })
    }

    /// Flushes the file and renames it over the path ([`rename_into_place`]).
    pub fn commit(mut self) -> Result<(), CliError> {
        let file = self.file.take().expect("a staged file is committed once");
        let io_err = |e: io::Error| CliError::io(format!("{}: {e}", self.path.display()));
        let flushed = file.into_inner().map_err(io::IntoInnerError::into_error);
        let Some(tmp) = &self.tmp else {
            return flushed.map(drop).map_err(io_err);
        };
        match flushed.and_then(|f| f.sync_all()) {
            Ok(()) => rename_into_place(tmp, &self.path, self.kind, false),
            Err(e) => {
                let _ = fs::remove_file(tmp);
                Err(io_err(e))
            }
        }
    }
}

impl Write for Staged {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file
            .as_mut()
            .expect("written before commit")
            .write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().expect("flushed before commit").flush()
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if self.file.take().is_some()
            && let Some(tmp) = &self.tmp
        {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// Writes `bytes` to `path` as a [`Staged`] file of `kind`.
pub fn write_atomically(path: &Path, kind: Kind, bytes: &[u8]) -> Result<(), CliError> {
    let mut staged = Staged::create(path, kind)?;
    staged
        .write_all(bytes)
        .map_err(|e| CliError::io(format!("{}: {e}", path.display())))?;
    staged.commit()
}
