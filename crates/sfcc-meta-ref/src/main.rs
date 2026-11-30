//! Cross-reference SFCC code against the metadata XML: a custom attribute or a
//! site preference the code names, but the metadata — where it extends that type
//! — does not define. Reads the checkout alone; no instance, no network.

mod check;
mod dead;
mod find;
mod finding;
mod report;
mod scan;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// Cross-reference SFCC code against the metadata it relies on.
#[derive(Parser)]
#[command(
    name = "sfcc-meta-ref",
    version,
    about,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    check: CheckArgs,
}

/// Find references to custom attributes and site preferences the metadata does not define.
#[derive(Args)]
struct CheckArgs {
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

#[derive(Subcommand)]
enum Command {
    /// List every place a custom attribute is used: `season` or `Product.season`.
    Find(FindArgs),
    /// List custom attributes the metadata defines but no code references.
    Dead(DeadArgs),
}

#[derive(Args)]
struct FindArgs {
    /// The attribute, optionally qualified by its object type.
    name: String,
    /// Emit the uses as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct DeadArgs {
    /// Emit the dead attributes as JSON.
    #[arg(long)]
    json: bool,
    /// Read the metadata from a git ref (a mirror branch) instead of the working tree.
    #[arg(long, value_name = "GIT-REF")]
    metadata_ref: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Find(args)) => find::run(&args.name, args.json),
        Some(Command::Dead(args)) => dead::run(args.metadata_ref.as_deref(), args.json),
        None => check_references(cli.check),
    }
}

fn check_references(args: CheckArgs) -> ExitCode {
    let files = scan::targets(&args.paths, args.changed_only);
    let metadata = scan::metadata(args.metadata_ref.as_deref());
    let findings = check::run(&files, &metadata);

    if args.json {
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
