// SPDX-License-Identifier: MIT OR Apache-2.0
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use xxhash_rust::xxh3::xxh3_128;

/// Bytes hashed per chunk; chunks are hashed in parallel.
pub const HASH_CHUNK: usize = 64 << 20;

/// xxh3-128 of each `HASH_CHUNK` chunk, then xxh3-128 over the length (little-endian `u64`)
/// followed by the chunk digests. The chunking is fixed, so the result does not depend on the
/// number of threads.
pub fn content_hash(bytes: &[u8]) -> [u8; 16] {
    content_hash_until(bytes, None).unwrap_or_default()
}

/// [`content_hash`] of the file at `path`, read one chunk at a time, so a file of any size is
/// hashed in [`HASH_CHUNK`] of memory: what an index would record of it, found without building
/// one.
pub fn file_content_hash(path: &Path) -> io::Result<[u8; 16]> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut chunk = vec![0; HASH_CHUNK];
    let mut outer = Vec::new();
    let mut length: u64 = 0;
    loop {
        let mut filled = 0;
        while filled < HASH_CHUNK {
            match file.read(&mut chunk[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if filled == 0 {
            break;
        }
        length += filled as u64;
        outer.extend_from_slice(&xxh3_128(&chunk[..filled]).to_le_bytes());
        if filled < HASH_CHUNK {
            break;
        }
    }
    let mut head = length.to_le_bytes().to_vec();
    head.extend_from_slice(&outer);
    Ok(xxh3_128(&head).to_le_bytes())
}

/// [`content_hash`], giving up between chunks once `cancel` is set (`None` then).
pub(crate) fn content_hash_until(
    bytes: &[u8],
    cancel: Option<&crate::model::CancelFlag>,
) -> Option<[u8; 16]> {
    let digests: Vec<Option<[u8; 16]>> = bytes
        .par_chunks(HASH_CHUNK)
        .map(|chunk| {
            if cancel.is_some_and(crate::model::CancelFlag::is_cancelled) {
                None
            } else {
                Some(xxh3_128(chunk).to_le_bytes())
            }
        })
        .collect();
    let digests: Vec<[u8; 16]> = digests.into_iter().collect::<Option<_>>()?;
    let mut outer = Vec::with_capacity(8 + digests.len() * 16);
    outer.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    for d in &digests {
        outer.extend_from_slice(d);
    }
    Some(xxh3_128(&outer).to_le_bytes())
}

/// The length and modification time (nanoseconds since the Unix epoch, 0 when unavailable) of a
/// file.
pub fn source_stat(path: &Path) -> io::Result<(u64, u64)> {
    let meta = std::fs::metadata(path)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    Ok((meta.len(), mtime))
}

/// A file named by what it holds: the length and the content hash the index keeps of its source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceFingerprint {
    /// The source's length in bytes.
    pub length: u64,
    /// The index's hash of the source's bytes: [`content_hash`], which is xxh3-128 of each 64 MiB
    /// chunk and then xxh3-128 over the length and those digests - not xxh3-128 of the file.
    pub hash: [u8; 16],
}

impl SourceFingerprint {
    /// `xxh3-128-chunked:` followed by the hash as 32 lower-case hex digits.
    pub fn hash_text(&self) -> String {
        let mut s = String::with_capacity(49);
        s.push_str("xxh3-128-chunked:");
        for b in self.hash {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }
}

/// The hash of [`SourceFingerprint::hash_text`] read back.
#[cfg_attr(not(feature = "json"), allow(dead_code))]
pub(crate) fn parse_hash_text(text: &str) -> Result<[u8; 16], String> {
    let hex = text
        .strip_prefix("xxh3-128-chunked:")
        .ok_or_else(|| format!("content hash `{text}` does not start with `xxh3-128-chunked:`"))?;
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("content hash `{text}` is not 32 hex digits"));
    }
    let mut out = [0; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file hashed a chunk at a time is hashed as its bytes are, on each side of a chunk's end.
    #[test]
    fn a_file_hashes_as_its_bytes_do() {
        let dir = tempfile::tempdir().unwrap();
        for len in [0, 1, 1000, HASH_CHUNK, HASH_CHUNK + 3] {
            let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let path = dir.path().join(format!("{len}"));
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(
                file_content_hash(&path).unwrap(),
                content_hash(&bytes),
                "{len}"
            );
        }
    }
}
