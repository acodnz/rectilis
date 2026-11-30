// SPDX-License-Identifier: MIT OR Apache-2.0
//! `gen-fixtures <out_dir> [--random N] [--viewer-cases]`: writes the synthetic GDSII and OASIS fixtures and a
//! manifest; `--viewer-cases` adds the viewer's golden-image cases, which are not in the manifest.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut out_dir: Option<PathBuf> = None;
    let mut random = 0u64;
    let mut viewer_cases = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--random" {
            match args.next().and_then(|v| v.parse().ok()) {
                Some(n) => random = n,
                None => return usage("--random needs a non-negative integer"),
            }
        } else if arg == "--viewer-cases" {
            viewer_cases = true;
        } else if out_dir.is_none() && !arg.starts_with("--") {
            out_dir = Some(PathBuf::from(arg));
        } else {
            return usage(&format!("unexpected argument {arg:?}"));
        }
    }
    let Some(out_dir) = out_dir else {
        return usage("missing <out_dir>");
    };
    let written = rectilis_fixtures::generate(&out_dir, random).and_then(|()| {
        if viewer_cases {
            rectilis_fixtures::generate_viewer_cases(&out_dir)
        } else {
            Ok(())
        }
    });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gen-fixtures: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage(msg: &str) -> ExitCode {
    eprintln!("gen-fixtures: {msg}\nusage: gen-fixtures <out_dir> [--random N] [--viewer-cases]");
    ExitCode::from(2)
}
