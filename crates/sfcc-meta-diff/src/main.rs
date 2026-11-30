//! Compare the SFCC metadata of two git refs and flag the changes that break
//! existing data or the code that reads it — a deletion, an incompatible type
//! change, a new mandatory flag, a dropped enum value. Reads the refs through
//! git; no instance, no checkout of the base.

mod diff;
mod finding;
mod load;
mod report;

use std::process::ExitCode;

use clap::Parser;

/// Flag destructive metadata changes between a base ref and the head.
#[derive(Parser)]
#[command(name = "sfcc-meta-diff", version, about)]
struct Cli {
    /// The base to compare against, e.g. origin/main.
    #[arg(long, value_name = "GIT-REF")]
    base: String,
    /// The head to compare; defaults to the working tree.
    #[arg(long, value_name = "GIT-REF")]
    head: Option<String>,
    /// Emit findings as JSON instead of the human report.
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let base = load::from_ref(&cli.base);
    let head = match &cli.head {
        Some(reference) => load::from_ref(reference),
        None => load::from_tree(),
    };
    let findings = diff::destructive(&base, &head);

    if cli.json {
        report::json(&findings);
    } else {
        report::human(&findings, base.is_loaded());
    }

    if findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
