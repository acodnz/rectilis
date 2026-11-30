// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read-only memory mapping. With `sparse`, one of the two modules in the crate that use `unsafe`.
#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::Path;

use memmap2::Mmap;

/// A multiple of every page size in common use (4 KiB, 16 KiB, 64 KiB), so a sub-range rounded to
/// it is page-aligned whatever the platform.
#[cfg(unix)]
const RELEASE_ALIGN: usize = 64 << 10;

/// A file mapped read-only.
pub struct Mapped {
    /// `None` for an empty file, which cannot be mapped.
    map: Option<Mmap>,
}

impl Mapped {
    /// Maps a file read-only. An empty file cannot be mapped, so it becomes a mapping of
    /// no bytes rather than an error. Anything but a regular file is refused before it is
    /// opened, since opening a pipe waits for a writer and none of them can be mapped.
    pub fn open(path: &Path) -> io::Result<Mapped> {
        if !std::fs::metadata(path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a regular file", path.display()),
            ));
        }
        let file = File::open(path)?;
        if file.metadata()?.len() == 0 {
            return Ok(Mapped { map: None });
        }
        // SAFETY: the mapping is only sound while the file is not modified in place. A published
        // index is never written to, only replaced by `rename`, so its mapping stays valid. For a
        // source layout this is an assumption about the user's storage: the build re-`stat`s the
        // source before publishing and fails with `Stale` if its length or mtime changed, and the
        // README says that replacing a layout in place while `rectilis` reads it can kill the process
        // (SIGBUS) while writing to a new name and renaming is safe.
        let map = unsafe { Mmap::map(&file)? };
        Ok(Mapped { map: Some(map) })
    }

    /// The mapped bytes, empty for an empty file.
    pub fn bytes(&self) -> &[u8] {
        self.map.as_deref().unwrap_or(&[])
    }

    /// How many bytes are mapped.
    pub fn len(&self) -> usize {
        self.bytes().len()
    }

    /// Whether the file held nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Hints that the file will be read front to back. Best effort.
    pub fn advise_sequential(&self) {
        #[cfg(unix)]
        if let Some(map) = &self.map {
            let _ = map.advise(memmap2::Advice::Sequential);
        }
    }

    /// Tells the kernel the pages inside `range` will not be needed again, so resident memory
    /// reflects what is held rather than what was read. Only whole aligned pages inside the range
    /// are released; best effort, and a no-op where the platform has no such hint.
    pub fn release(&self, range: Range<usize>) {
        #[cfg(unix)]
        if let Some(map) = &self.map {
            let start = range.start.div_ceil(RELEASE_ALIGN) * RELEASE_ALIGN;
            let end = range.end.min(map.len()) / RELEASE_ALIGN * RELEASE_ALIGN;
            if start < end {
                // SAFETY: the mapping is read-only and file-backed, so dropping its pages only
                // makes the next access read them from the file again; no data is lost.
                let _ = unsafe {
                    map.unchecked_advise_range(
                        memmap2::UncheckedAdvice::DontNeed,
                        start,
                        end - start,
                    )
                };
            }
        }
        #[cfg(not(unix))]
        let _ = range;
    }
}

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        self.bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::Mapped;

    #[test]
    fn maps_reads_and_releases() {
        let dir = std::env::temp_dir().join(format!("rectilis-index-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big");
        std::fs::write(&big, vec![7u8; 300 << 10]).unwrap();
        let m = Mapped::open(&big).unwrap();
        m.advise_sequential();
        m.release(0..m.len());
        assert_eq!((m.len(), m.bytes()[299 << 10]), (300 << 10, 7));
        let empty = dir.join("empty");
        std::fs::write(&empty, b"").unwrap();
        let m = Mapped::open(&empty).unwrap();
        assert!(m.is_empty() && m.bytes().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
