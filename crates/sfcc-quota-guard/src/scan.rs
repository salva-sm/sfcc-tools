//! Which files to read, and the workspace that gives a file its cartridge
//! context. Both answer from the checkout alone — the only configuration touched
//! is the cartridge order, through `isml_lsp`, which already drops every `dw.json`
//! key but `cartridge`.

use std::path::{Path, PathBuf};
use std::process::Command;

use isml_lsp::workspace::Workspace;

const EXTENSIONS: [&str; 3] = ["js", "ds", "isml"];
const SKIPPED: [&str; 6] = [
    "node_modules",
    ".git",
    "static",
    "build",
    "dist",
    "coverage",
];

/// Scan from the current directory. Settings are empty: the rules need only the
/// cartridge layout, not a site's preferences.
pub fn workspace() -> Workspace {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    Workspace::scan(&[root], &serde_json::Value::Null)
}

/// The files to check: the diff since a git ref, the working-tree diff, or a
/// walk of the given paths (the current directory when none are named).
pub fn targets(paths: &[PathBuf], changed_only: bool, since: Option<&str>) -> Vec<PathBuf> {
    if let Some(reference) = since {
        let range = format!("{reference}...HEAD");
        return source_files(git_diff(&["diff", "--name-only", &range]));
    }
    if changed_only {
        return changed();
    }
    let roots: Vec<PathBuf> = if paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        paths.to_vec()
    };
    let mut out = Vec::new();
    for root in &roots {
        collect(root, &mut out);
    }
    out
}

fn collect(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if is_source(path) {
            out.push(path.to_path_buf());
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let child = entry.path();
        if child.is_dir() {
            let skip = child
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| SKIPPED.contains(&n));
            if !skip {
                collect(&child, out);
            }
        } else if is_source(&child) {
            out.push(child);
        }
    }
}

fn is_source(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e))
}

/// Staged and unstaged changes, keeping only source files that still exist (a
/// deletion has nothing to scan).
fn changed() -> Vec<PathBuf> {
    let mut names = git_diff(&["diff", "--name-only"]);
    names.extend(git_diff(&["diff", "--name-only", "--staged"]));
    source_files(names)
}

fn git_diff(args: &[&str]) -> Vec<String> {
    let Ok(output) = Command::new("git").args(args).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

/// The source files among `names` that still exist, sorted and deduped.
fn source_files(names: Vec<String>) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = names
        .into_iter()
        .map(PathBuf::from)
        .filter(|path| is_source(path) && path.exists())
        .collect();
    files.sort();
    files.dedup();
    files
}
