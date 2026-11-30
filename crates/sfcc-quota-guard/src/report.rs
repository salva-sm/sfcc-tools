//! Two ways out: the human report (suppressed findings hidden) and `--json`
//! (everything, suppressed flagged) for a git hook, CI or the MCP tool.

use crate::finding::{Finding, Severity};

pub fn json(findings: &[Finding]) {
    match serde_json::to_string_pretty(findings) {
        Ok(text) => println!("{text}"),
        Err(_) => println!("[]"),
    }
}

pub fn human(findings: &[Finding], scanned: usize) {
    let shown: Vec<&Finding> = findings.iter().filter(|f| !f.suppressed).collect();

    let mut current = "";
    for finding in &shown {
        if finding.file != current {
            println!("\n{}", finding.file);
            current = &finding.file;
        }
        println!(
            "  {:<5} {:<20} line {:<4} {}",
            finding.severity.label(),
            finding.rule,
            finding.line,
            finding.context.label(),
        );
        println!("      {}", finding.message);
        println!("      \u{2192} {}", finding.fix);
    }

    let count = |severity| shown.iter().filter(|f| f.severity == severity).count();
    let suppressed = findings.len() - shown.len();
    println!(
        "\n  {} high \u{b7} {} warn \u{b7} {} info \u{b7} {} suppressed        scanned {} files",
        count(Severity::High),
        count(Severity::Warn),
        count(Severity::Info),
        suppressed,
        scanned,
    );
}
