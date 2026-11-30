// SPDX-License-Identifier: MIT OR Apache-2.0
//! `gen-soc --out <file.oas> --target-bytes 1G [--seed 1]`: writes a synthetic OASIS layout shaped
//! like a system on chip, 14 levels deep and uneven (see `rectilis_fixtures::generate_soc`).

use std::path::PathBuf;
use std::process::ExitCode;

use rectilis_fixtures::{SocOptions, generate_soc};

const USAGE: &str = "usage: gen-soc --out <file.oas> --target-bytes <N[K|M|G]> [--seed N]";

/// `1073741824`, `512M`, `1G`: binary multiples.
fn parse_size(s: &str) -> Option<u64> {
    let (digits, unit) = match s.char_indices().last()? {
        (i, 'K' | 'k') => (&s[..i], 1u64 << 10),
        (i, 'M' | 'm') => (&s[..i], 1 << 20),
        (i, 'G' | 'g') => (&s[..i], 1 << 30),
        _ => (s, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(unit)
}

fn main() -> ExitCode {
    let (mut out, mut target, mut seed) = (None, None, 1u64);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |what: &str| args.next().ok_or_else(|| format!("{what} needs a value"));
        let parsed = match arg.as_str() {
            "--out" => value("--out").map(|v| out = Some(PathBuf::from(v))),
            "--target-bytes" => value("--target-bytes").and_then(|v| {
                target = Some(parse_size(&v).ok_or("--target-bytes needs a size such as 1G")?);
                Ok(())
            }),
            "--seed" => value("--seed").and_then(|v| {
                seed = v.parse().map_err(|_| "--seed needs a number".to_string())?;
                Ok(())
            }),
            other => Err(format!("unexpected argument {other:?}")),
        };
        if let Err(msg) = parsed {
            eprintln!("gen-soc: {msg}\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    let (Some(out), Some(target_bytes)) = (out, target) else {
        eprintln!("gen-soc: --out and --target-bytes are required\n{USAGE}");
        return ExitCode::from(2);
    };
    match generate_soc(&out, &SocOptions { target_bytes, seed }) {
        Ok(r) => {
            println!(
                "{{\"bytes\": {}, \"cells\": {}, \"depth\": {}, \"synthetic\": true}}",
                r.bytes, r.cells, r.depth
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("gen-soc: {e}");
            ExitCode::FAILURE
        }
    }
}
