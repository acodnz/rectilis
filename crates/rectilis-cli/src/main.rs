// SPDX-License-Identifier: MIT OR Apache-2.0
//! The `rectilis` command line. Its exit codes are the table `ExitClass` in
//! `rectilis_index::error` and `docs/errors.md`: 0 success, 1 usage, 2 the input could not be read
//! (and `diff` with a layer it could not compare), 3 I/O or lock error, 4 a verdict (not a failure:
//! the run worked and the answer is not clean), 101 a panic. Which of 1, 2 and 3 a failure earns is
//! decided by its code.
#![deny(unsafe_code)]
mod annotate;
mod args;
mod cmd;
mod files;
mod heap;
mod output;
mod raster;
mod rss;
mod session;

use std::process::ExitCode;

use clap::Parser;
use rectilis_index::ExitClass;

use args::{Cli, Command};
use cmd::{CliError, print_value};

#[cfg(feature = "count-heap")]
#[global_allocator]
static HEAP: rectilis_heap::Heap = rectilis_heap::Heap;

fn main() -> ExitCode {
    #[cfg(feature = "count-heap")]
    heap::start_from_env();
    if let Some(code) = session::record_if_asked() {
        return code;
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if !e.use_stderr() {
                let _ = e.print();
                return ExitCode::SUCCESS;
            }
            // The flag cannot be read from a parse that failed, so look for it in the arguments.
            let json = std::env::args_os()
                .skip(1)
                .take_while(|a| a != "--")
                .any(|a| a == "--json");
            if json {
                let text = e.render().to_string();
                // The first paragraph is the whole complaint: a missing argument is named on the
                // lines after "were not provided:", and the usage and tip after the blank line are
                // for a person.
                let message = text
                    .trim_start_matches("error: ")
                    .lines()
                    .take_while(|l| !l.trim().is_empty())
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" ");
                println!("{}", CliError::usage(message).json());
            } else {
                let _ = e.print();
            }
            return ExitCode::from(ExitClass::Usage.exit_code());
        }
    };
    let g = &cli.global;
    if let Err(e) = files::Files::of(&cli.command, g).check() {
        return report_error(&e, g.json);
    }
    // `diff`, `check`, `compare` and `replay` answer with a verdict as well as a report, so each decides
    // its own exit class.
    if let Command::Diff(a) = &cli.command {
        return match cmd::diff::run(a, g) {
            Ok((value, class)) => {
                print_value(&value, g.json);
                ExitCode::from(class.exit_code())
            }
            Err(e) => report_error(&e, g.json),
        };
    }
    if let Command::Check(a) = &cli.command {
        return match cmd::check::run(a, g) {
            Ok((value, class)) => {
                print_value(&value, g.json);
                ExitCode::from(class.exit_code())
            }
            Err(e) => report_error(&e, g.json),
        };
    }
    if let Command::Compare(a) = &cli.command {
        return match cmd::compare::run(a, g) {
            Ok((value, class)) => {
                print_value(&value, g.json);
                ExitCode::from(class.exit_code())
            }
            Err(e) => report_error(&e, g.json),
        };
    }
    if let Command::Replay(a) = &cli.command {
        return match cmd::replay::run(a, g) {
            Ok((value, class)) => {
                print_value(&value, g.json);
                ExitCode::from(class.exit_code())
            }
            Err(e) => report_error(&e, g.json),
        };
    }
    let result = match &cli.command {
        Command::Index(a) => cmd::index::run(a, g).map(Some),
        Command::Info(a) => cmd::info::run(a, g).map(Some),
        Command::Stats(a) => cmd::stats::run(a, g).map(|()| None),
        Command::Clip(a) => cmd::clip::run(a, g).map(Some),
        Command::Filter(a) => cmd::filter::run(a, g).map(Some),
        Command::Rewrite(a) => cmd::rewrite::run(a, g).map(Some),
        Command::Apply(a) => cmd::apply::run(a, g).map(Some),
        Command::Render(a) => cmd::render::run(a, g).map(Some),
        Command::View(a) => cmd::view::run(a, g),
        Command::Measure(a) => cmd::measure::run(a, g).map(Some),
        Command::Results(a) => cmd::results::run(a, g).map(Some),
        // Handled above, where their verdicts become the exit code.
        Command::Diff(_) | Command::Check(_) | Command::Compare(_) | Command::Replay(_) => {
            unreachable!("diff, check, compare and replay are answered before this match")
        }
    };
    match result {
        Ok(value) => {
            if let Some(value) = value {
                print_value(&value, g.json);
            }
            ExitCode::SUCCESS
        }
        Err(e) => report_error(&e, g.json),
    }
}

fn report_error(e: &CliError, json: bool) -> ExitCode {
    if json {
        println!("{}", e.json());
    } else {
        eprintln!("error: {e}");
    }
    ExitCode::from(e.exit_code())
}
