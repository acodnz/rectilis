// SPDX-License-Identifier: MIT OR Apache-2.0
//! `gen-large --from <seed.gds> --out <file.oas> --target-bytes 1G --mode hier|flat [--seed 1]
//! [--fill]`: writes a large synthetic OASIS layout built from a real GDSII design.

use std::path::PathBuf;
use std::process::ExitCode;

use rectilis_fixtures::{LargeMode, LargeOptions, generate_large};

const USAGE: &str = "usage: gen-large --from <seed.gds> --out <file.oas> --target-bytes <N[K|M|G]> \
                     --mode hier|flat [--seed N] [--fill]";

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
    let (mut from, mut out, mut target, mut mode) = (None, None, None, None);
    let (mut seed, mut fill) = (1u64, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |what: &str| args.next().ok_or_else(|| format!("{what} needs a value"));
        let parsed = match arg.as_str() {
            "--from" => value("--from").map(|v| from = Some(PathBuf::from(v))),
            "--out" => value("--out").map(|v| out = Some(PathBuf::from(v))),
            "--target-bytes" => value("--target-bytes").and_then(|v| {
                target = Some(parse_size(&v).ok_or("--target-bytes needs a size such as 1G")?);
                Ok(())
            }),
            "--mode" => value("--mode").and_then(|v| match v.as_str() {
                "hier" => {
                    mode = Some(LargeMode::Hierarchical);
                    Ok(())
                }
                "flat" => {
                    mode = Some(LargeMode::Flat);
                    Ok(())
                }
                _ => Err("--mode is hier or flat".to_string()),
            }),
            "--seed" => value("--seed").and_then(|v| {
                seed = v.parse().map_err(|_| "--seed needs a number".to_string())?;
                Ok(())
            }),
            "--fill" => {
                fill = true;
                Ok(())
            }
            other => Err(format!("unexpected argument {other:?}")),
        };
        if let Err(msg) = parsed {
            return usage(&msg);
        }
    }
    let (Some(from), Some(out), Some(target_bytes), Some(mode)) = (from, out, target, mode) else {
        return usage("--from, --out, --target-bytes and --mode are required");
    };
    let opts = LargeOptions {
        target_bytes,
        mode,
        seed,
        fill,
    };
    match generate_large(&from, &out, &opts) {
        Ok(r) => {
            println!(
                "{{\"bytes\": {}, \"cells\": {}, \"copies\": {}, \"synthetic\": true}}",
                r.bytes, r.cells, r.copies
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("gen-large: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage(msg: &str) -> ExitCode {
    eprintln!("gen-large: {msg}\n{USAGE}");
    ExitCode::from(2)
}
