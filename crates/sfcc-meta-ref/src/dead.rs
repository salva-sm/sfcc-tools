//! `dead`: custom attributes the metadata defines but no code references.
//! Heuristic — a dynamic `custom[expr]` access or a concatenated preference name
//! is invisible — so it only informs, never gates.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use isml_lsp::custom;
use isml_lsp::metadata::Metadata;
use serde::Serialize;

use crate::scan;

#[derive(Debug, Serialize)]
pub struct Dead {
    #[serde(rename = "type")]
    pub type_id: String,
    pub attribute: String,
}

pub fn run(metadata_ref: Option<&str>, json: bool) -> ExitCode {
    let metadata = scan::metadata(metadata_ref);
    if !metadata.is_loaded() {
        println!(
            "no metadata found — nothing to sweep. Run where the objecttype XML lives, or pass --metadata-ref."
        );
        return ExitCode::SUCCESS;
    }

    let referenced = referenced(&scan::targets(&[], false));
    let dead = unreferenced(&metadata, &referenced);

    if json {
        let text = serde_json::to_string_pretty(&dead).unwrap_or_else(|_| "[]".to_string());
        println!("{text}");
    } else {
        report(&dead);
    }
    ExitCode::SUCCESS
}

/// Every `(type, attribute)` the code names, over all candidate types of each access.
fn referenced(files: &[PathBuf]) -> HashSet<(String, String)> {
    let mut set = HashSet::new();
    for file in files {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines() {
            for access in custom::accesses(line)
                .into_iter()
                .chain(custom::preferences(line))
            {
                for type_id in access.types {
                    set.insert(((*type_id).to_string(), access.attribute.clone()));
                }
            }
        }
    }
    set
}

fn unreferenced(metadata: &Metadata, referenced: &HashSet<(String, String)>) -> Vec<Dead> {
    let mut dead = Vec::new();
    for type_id in metadata.type_ids() {
        let Some(attributes) = metadata.attributes_of(type_id) else {
            continue;
        };
        for attribute in attributes.keys() {
            if !referenced.contains(&(type_id.to_string(), attribute.clone())) {
                dead.push(Dead {
                    type_id: type_id.to_string(),
                    attribute: attribute.clone(),
                });
            }
        }
    }
    dead.sort_by(|a, b| {
        a.type_id
            .cmp(&b.type_id)
            .then(a.attribute.cmp(&b.attribute))
    });
    dead
}

fn report(dead: &[Dead]) {
    if dead.is_empty() {
        println!("no dead custom attributes");
        return;
    }
    println!("DEAD — defined in the metadata, referenced nowhere");
    for entry in dead {
        println!("  {}.{}", entry.type_id, entry.attribute);
    }
    println!(
        "\n  {} dead (heuristic — a dynamic access is invisible here)",
        dead.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<metadata>
    <type-extension type-id="Product">
        <custom-attribute-definitions>
            <attribute-definition attribute-id="season"><type>string</type></attribute-definition>
            <attribute-definition attribute-id="legacyFlag"><type>boolean</type></attribute-definition>
        </custom-attribute-definitions>
    </type-extension>
</metadata>
"#;

    fn metadata(test: &str) -> Metadata {
        let directory = std::env::temp_dir().join(format!("sfcc-meta-ref-dead-{test}"));
        let _ = fs::create_dir_all(&directory);
        fs::write(directory.join("system-objecttype-extensions.xml"), SAMPLE).unwrap();
        Metadata::scan(&[directory])
    }

    fn referenced_set(pairs: &[(&str, &str)]) -> HashSet<(String, String)> {
        pairs
            .iter()
            .map(|(type_id, attribute)| (type_id.to_string(), attribute.to_string()))
            .collect()
    }

    #[test]
    fn an_attribute_with_no_reference_is_dead() {
        let dead = unreferenced(
            &metadata("unref"),
            &referenced_set(&[("Product", "season")]),
        );
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].attribute, "legacyFlag");
    }

    #[test]
    fn a_fully_referenced_type_has_no_dead() {
        let referenced = referenced_set(&[("Product", "season"), ("Product", "legacyFlag")]);
        assert!(unreferenced(&metadata("allref"), &referenced).is_empty());
    }
}
