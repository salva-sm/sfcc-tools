//! Static detector of SFCC cartridge code that blows API quotas or adds request
//! latency. Reads the checkout alone — no instance, no network — and reuses the
//! `isml_lsp` parser and `dw.*` type inference, so a rule fires on the resolved
//! receiver type, not a name match.

mod finding;
mod isml_scan;
mod report;
mod rules;
mod scan;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

use finding::Severity;

/// Flag the code patterns that cost an SFCC request its quota or its latency.
#[derive(Parser)]
#[command(name = "sfcc-quota-guard", version, about)]
struct Cli {
    /// Files or directories to scan. Defaults to the current directory.
    paths: Vec<PathBuf>,
    /// Scan only the files changed in the working tree, staged or not.
    #[arg(long)]
    changed_only: bool,
    /// Emit findings as JSON instead of the human report.
    #[arg(long)]
    json: bool,
    /// Exit non-zero once a finding reaches this severity.
    #[arg(long, value_enum, default_value = "high")]
    fail_on: Severity,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let files = scan::targets(&cli.paths, cli.changed_only);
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

    if cli.json {
        report::json(&findings);
    } else {
        report::human(&findings, files.len());
    }

    let worst = findings
        .iter()
        .filter(|f| !f.suppressed)
        .map(|f| f.severity)
        .max();
    match worst {
        Some(severity) if severity >= cli.fail_on => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    }
}
