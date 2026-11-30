// SPDX-License-Identifier: MIT OR Apache-2.0
//! Synthetic GDSII and OASIS fixtures: named hand-built cases, seeded random libraries and the writers that
//! puts them on disk with a manifest.
//!
//! Every public item carries its own documentation, which the crate root denies going
//! without: the generated reference is the only reference this library has.
#![deny(missing_docs)]

mod cases;
pub mod external_dir;
mod large;
mod leafy;
mod oasis_cases;
mod oasis_raw;
mod random;
mod soc;
mod viewer_oasis;

use std::fs;
use std::io;
use std::path::Path;

use rectilis_gds::{Library, write_library};
use rectilis_oasis::write_oasis;
use serde::Serialize;

pub use cases::{
    COARSE_FLAT_VIEW, DENSE_RECTS_VIEW, Exactness, FixtureCase, cases, coarse_flat_case,
    dense_rects_case, viewer_cases,
};
pub use large::{LargeMode, LargeOptions, LargeReport, generate_large};
pub use leafy::generate_leafy;
pub use oasis_cases::{OasisFixtureCase, instancing_case, oasis_cases};
pub use oasis_raw::{OasisRawCase, oasis_raw_cases};
pub use random::{random_library, random_top};
pub use soc::{SOC_DEPTH, SocOptions, SocReport, generate_soc};
pub use viewer_oasis::{
    LONG_EXPLICIT, cell_chain_oasis, flat_placements_oasis, layers_oasis, many_cells_oasis,
    named_layers_oasis, placements_oasis, transforms_oasis,
};

/// One line of `manifest.json`.
#[derive(Debug, Serialize)]
struct ManifestEntry {
    file: String,
    top: String,
    exactness: Exactness,
    format: &'static str,
}

/// Serialises a library to GDSII bytes.
pub fn library_bytes(lib: &Library) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    write_library(lib, &mut bytes)?;
    Ok(bytes)
}

/// Serialises an OASIS case with its own write options.
pub fn oasis_bytes(case: &OasisFixtureCase) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    write_oasis(&case.library, &case.options, &mut bytes)?;
    Ok(bytes)
}

/// Writes every case, `random_count` random libraries (seeds `0..random_count`) and
/// `manifest.json` into `out_dir`, creating it when missing. Output is deterministic.
pub fn generate(out_dir: &Path, random_count: u64) -> io::Result<()> {
    fs::create_dir_all(out_dir)?;
    let mut manifest = Vec::new();
    for case in cases() {
        let file = format!("{}.gds", case.name);
        fs::write(out_dir.join(&file), library_bytes(&case.library)?)?;
        manifest.push(ManifestEntry {
            file,
            top: case.top,
            exactness: case.exactness,
            format: "gds",
        });
    }
    for seed in 0..random_count {
        let lib = random_library(seed);
        let file = format!("random_{seed}.gds");
        fs::write(out_dir.join(&file), library_bytes(&lib)?)?;
        manifest.push(ManifestEntry {
            file,
            top: random_top(&lib),
            exactness: Exactness::Exact,
            format: "gds",
        });
    }
    for case in oasis_cases() {
        let file = format!("{}.oas", case.name);
        fs::write(out_dir.join(&file), oasis_bytes(&case)?)?;
        manifest.push(ManifestEntry {
            file,
            top: case.top,
            exactness: case.exactness,
            format: "oasis",
        });
    }
    for case in oasis_raw_cases() {
        let file = format!("{}.oas", case.name);
        fs::write(out_dir.join(&file), &case.bytes)?;
        manifest.push(ManifestEntry {
            file,
            top: case.top,
            exactness: case.exactness,
            format: "oasis",
        });
    }
    let json = serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?;
    fs::write(out_dir.join("manifest.json"), json + "\n")
}

/// Writes the viewer's own cases (`viewer_cases`) into `out_dir`, creating it when missing, with no
/// manifest. `gen-fixtures --viewer-cases` does this after `generate`.
pub fn generate_viewer_cases(out_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(out_dir)?;
    for case in viewer_cases() {
        fs::write(
            out_dir.join(format!("{}.gds", case.name)),
            library_bytes(&case.library)?,
        )?;
    }
    Ok(())
}
