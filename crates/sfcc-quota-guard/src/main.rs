//! Static detector of SFCC cartridge code that blows API quotas or adds request
//! latency. Reads the checkout alone — no instance, no network — and reuses the
//! `isml_lsp` parser and `dw.*` type inference, so a rule fires on the resolved
//! receiver type, not a name match.

mod finding;
mod githook;
mod isml_scan;
mod report;
mod rules;
mod scan;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use finding::Severity;

#[derive(Parser)]
#[command(
    name = "sfcc-quota-guard",
    version,
    about,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    scan: ScanArgs,
}

/// Flag the code patterns that cost an SFCC request its quota or its latency.
#[derive(Args)]
struct ScanArgs {
    /// Files or directories to scan. Defaults to the current directory.
    paths: Vec<PathBuf>,
    /// Scan only the files changed in the working tree, staged or not.
    #[arg(long)]
    changed_only: bool,
    /// Scan only the files changed since a git ref (e.g. origin/main), for a pre-push check.
    #[arg(long, value_name = "GIT-REF", conflicts_with = "changed_only")]
    since: Option<String>,
    /// Emit findings as JSON instead of the human report.
    #[arg(long)]
    json: bool,
    /// Exit non-zero once a finding reaches this severity.
    #[arg(long, value_enum, default_value = "high")]
    fail_on: Severity,
}

#[derive(Subcommand)]
enum Command {
    /// Install a git hook that runs quota-guard on what a commit or push changes.
    InstallHook(githook::InstallHookArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::InstallHook(args)) => githook::install(&args),
        None => run(cli.scan),
    }
}

fn run(args: ScanArgs) -> ExitCode {
    let files = scan::targets(&args.paths, args.changed_only, args.since.as_deref());
    let workspace = scan::workspace();

    let mut findings = Vec::new();
    for file in &files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        findings.extend(rules::inspect(file, &text, &workspace));
        if file.extension().and_then(|e| e.to_str()) == Some("isml") {
            findings.extend(isml_scan::inspect(file, &text));
        }
    }
    findings.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));

    if args.json {
        report::json(&findings);
    } else {
        report::human(&findings, files.len());
    }

    let worst = findings
        .iter()
        .filter(|finding| !finding.suppressed)
        .map(|finding| finding.severity)
        .max();
    match worst {
        Some(severity) if severity >= args.fail_on => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    }
}
