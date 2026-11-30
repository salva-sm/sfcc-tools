//! What a rule reports, and the two axes that rank it: how costly the pattern is
//! (`Severity`) and where the code runs (`Context`). A finding never carries the
//! value of a literal — only identifiers, member paths and a position — so a
//! hardcoded secret or a test datum cannot leak through the report or `--json`.

use std::path::Path;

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

    /// One step more severe, because the same pattern bites harder in a loop.
    pub fn escalated(self) -> Severity {
        match self {
            Severity::Info => Severity::Warn,
            Severity::Warn | Severity::High => Severity::High,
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
    /// Where a file runs, by its place in the cartridge. Path heuristics for now;
    /// hooks.json and steptypes.json would sharpen hook and job.
    pub fn of(file: &Path) -> Context {
        let path = file.to_string_lossy().replace('\\', "/");
        if path.contains("/controllers/")
            || path.contains("/templates/")
            || path.contains("/models/")
        {
            Context::Storefront
        } else if path.contains("/jobs/") || path.contains("steptypes") {
            Context::Job
        } else if path.contains("/hooks/") {
            Context::Hook
        } else {
            Context::Unknown
        }
    }

    pub fn on_request_path(self) -> bool {
        matches!(self, Context::Storefront | Context::Hook)
    }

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
