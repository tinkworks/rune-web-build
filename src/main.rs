//! Builds a Rune app for the browser, checks its size against a budget, and checks that it starts.

use std::process::ExitCode;

use clap::Parser;

/// No answer: nothing was done.
const NO_ANSWER: u8 = 2;

#[derive(Parser)]
#[command(name = "rune-web-build", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    eprintln!("rune-web-build: nothing is built yet, so nothing was done");
    ExitCode::from(NO_ANSWER)
}
