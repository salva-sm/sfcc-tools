//! What a rule reports, and the two axes that rank it: how costly the pattern is
//! (`Severity`) and where the code runs (`Context`). A finding never carries the
//! value of a literal — only identifiers, member paths and a position — so a
//! hardcoded secret or a test datum cannot leak through the report or `--json`.

use clap::ValueEnum;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    High,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warn => "warn",
            Severity::High => "high",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Context {
    Storefront,
    Hook,
    Job,
    Unknown,
}

impl Context {
    pub fn label(self) -> &'static str {
        match self {
            Context::Storefront => "storefront",
            Context::Hook => "hook",
            Context::Job => "job",
            Context::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub rule: &'static str,
    pub severity: Severity,
    pub context: Context,
    pub message: String,
    pub fix: &'static str,
    /// An inline `quota-guard:allow <rule> reason="..."` kept the finding but
    /// marks it acknowledged. It stays in `--json`; the human report hides it.
    pub suppressed: bool,
}
