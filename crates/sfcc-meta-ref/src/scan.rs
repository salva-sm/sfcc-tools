//! Which files to read, and the metadata to check them against — both from the
//! checkout alone, never a live instance.

use std::path::{Path, PathBuf};
use std::process::Command;

use isml_lsp::metadata::Metadata;

const EXTENSIONS: [&str; 3] = ["js", "ds", "isml"];
const SKIPPED: [&str; 6] = [
    "node_modules",
    ".git",
    "static",
    "build",
    "dist",
    "coverage",
];

/// The metadata of the working tree, plus a git-ref mirror when one is named.
pub fn metadata(reference: Option<&str>) -> Metadata {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let roots = [root];
    let mut metadata = Metadata::scan(&roots);
    if let Some(reference) = reference {
        metadata.absorb_ref(&roots, reference);
    }
    metadata
}

pub fn targets(paths: &[PathBuf], changed_only: bool) -> Vec<PathBuf> {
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

fn changed() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for args in [
        ["diff", "--name-only"].as_slice(),
        ["diff", "--name-only", "--staged"].as_slice(),
    ] {
        let Ok(output) = Command::new("git").args(args).output() else {
            continue;
        };
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let path = PathBuf::from(line);
            if is_source(&path) && path.exists() {
                files.push(path);
            }
        }
    }
    files.sort();
    files.dedup();
    files
}
