//! The two metadata snapshots to compare, both from git: a base ref read without
//! checkout, and the head — the working tree, or another ref.

use std::path::PathBuf;

use isml_lsp::metadata::Metadata;

pub fn from_ref(reference: &str) -> Metadata {
    let mut metadata = Metadata::default();
    metadata.absorb_ref(&roots(), reference);
    metadata
}

pub fn from_tree() -> Metadata {
    Metadata::scan(&roots())
}

fn roots() -> [PathBuf; 1] {
    [std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))]
}
