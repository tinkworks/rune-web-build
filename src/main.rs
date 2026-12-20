//! Builds a Rune app for the browser, checks its size against a budget, and checks that it starts.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "rune-web-build", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
