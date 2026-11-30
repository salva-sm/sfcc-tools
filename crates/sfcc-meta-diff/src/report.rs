//! The human report and `--json`. When the base ref carries no metadata, say so —
//! otherwise "no destructive changes" would be mistaken for "the base was checked".

use crate::finding::Finding;

pub fn json(findings: &[Finding]) {
    match serde_json::to_string_pretty(findings) {
        Ok(text) => println!("{text}"),
        Err(_) => println!("[]"),
    }
}

pub fn human(findings: &[Finding], base_loaded: bool) {
    if !base_loaded {
        println!(
            "the base ref carries no metadata — nothing to compare. Is --base a ref with the objecttype XML?"
        );
        return;
    }
    if findings.is_empty() {
        println!("no destructive metadata changes");
        return;
    }

    for finding in findings {
        println!("  {:<20} {}", finding.rule, finding.message);
    }
    println!("\n  {} destructive change(s)", findings.len());
}
