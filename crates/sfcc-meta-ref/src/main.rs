//! Cross-reference SFCC code against the metadata XML: a custom attribute or a
//! site preference the code names, but the metadata — where it extends that type
//! — does not define. Reads the checkout alone; no instance, no network.

mod check;
mod finding;
mod report;
mod scan;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

/// Find references to custom attributes and site preferences the metadata does not define.
#[derive(Parser)]
#[command(name = "sfcc-meta-ref", version, about)]
struct Cli {
    /// Files or directories to scan. Defaults to the current directory.
    paths: Vec<PathBuf>,
    /// Scan only the files changed in the working tree, staged or not.
    #[arg(long)]
    changed_only: bool,
    /// Emit findings as JSON instead of the human report.
    #[arg(long)]
    json: bool,
    /// Read the metadata from a git ref (a mirror branch) instead of the working tree.
    #[arg(long, value_name = "GIT-REF")]
    metadata_ref: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let files = scan::targets(&cli.paths, cli.changed_only);
    let metadata = scan::metadata(cli.metadata_ref.as_deref());
    let findings = check::run(&files, &metadata);

    if cli.json {
        report::json(&findings);
    } else {
        report::human(&findings, &metadata, files.len());
    }

    if findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
