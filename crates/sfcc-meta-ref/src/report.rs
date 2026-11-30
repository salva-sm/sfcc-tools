//! The human report and `--json`. When no metadata loaded, say so — otherwise a
//! clean "0 broken" would be mistaken for "all references check out".

use isml_lsp::metadata::Metadata;

use crate::finding::Finding;

pub fn json(findings: &[Finding]) {
    match serde_json::to_string_pretty(findings) {
        Ok(text) => println!("{text}"),
        Err(_) => println!("[]"),
    }
}

pub fn human(findings: &[Finding], metadata: &Metadata, scanned: usize) {
    if !metadata.is_loaded() {
        println!(
            "no metadata found — nothing checked. Run where the objecttype XML lives, or pass --metadata-ref."
        );
        return;
    }

    let mut current = "";
    for finding in findings {
        if finding.file != current {
            println!("\n{}", finding.file);
            current = &finding.file;
        }
        println!(
            "  {:<24} line {:<4} {}",
            finding.rule, finding.line, finding.message,
        );
        if let Some(suggestion) = &finding.suggestion {
            println!("      \u{2192} did you mean `{suggestion}`?");
        }
    }

    println!(
        "\n  {} broken        scanned {} files",
        findings.len(),
        scanned
    );
}

pub fn found(uses: &[Finding], name: &str) {
    let mut current = "";
    for location in uses {
        if location.file != current {
            println!("\n{}", location.file);
            current = &location.file;
        }
        println!("  line {:<4} {}", location.line, location.message);
    }
    println!("\n  {} uses of {name}", uses.len());
}
