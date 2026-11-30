//! The broken-reference check. Conservative by construction: no metadata at all,
//! or a type the metadata never mentions, means nothing is reported — absence of
//! a schema is not proof of a typo.

use std::fs;
use std::path::{Path, PathBuf};

use isml_lsp::custom::{self, Access};
use isml_lsp::metadata::{Metadata, SITE_PREFERENCES};

use crate::finding::Finding;

/// How far a defined attribute can be from the written one and still be offered.
const SUGGESTION_LIMIT: usize = 2;

pub fn run(files: &[PathBuf], metadata: &Metadata) -> Vec<Finding> {
    if !metadata.is_loaded() {
        return Vec::new();
    }
    let mut findings = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        findings.extend(check_text(metadata, file, &text));
    }
    findings
}

fn check_text(metadata: &Metadata, file: &Path, text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (row, line) in text.lines().enumerate() {
        for access in custom::accesses(line) {
            if let Some(finding) = broken(metadata, &access, file, row) {
                findings.push(finding);
            }
        }
        for access in custom::preferences(line) {
            if let Some(finding) = broken(metadata, &access, file, row) {
                findings.push(finding);
            }
        }
    }
    findings
}

fn broken(metadata: &Metadata, access: &Access, file: &Path, row: usize) -> Option<Finding> {
    let known: Vec<&str> = access
        .types
        .iter()
        .copied()
        .filter(|type_id| metadata.knows(type_id))
        .collect();
    if known.is_empty() {
        return None;
    }
    if known
        .iter()
        .any(|type_id| metadata.attribute(type_id, &access.attribute).is_some())
    {
        return None;
    }

    let preference = access.types.len() == 1 && access.types[0] == SITE_PREFERENCES;
    Some(Finding {
        file: file.display().to_string(),
        line: row + 1,
        col: access.start + 1,
        rule: if preference {
            "broken-site-preference"
        } else {
            "broken-custom-attribute"
        },
        message: if preference {
            format!("no site preference `{}`", access.attribute)
        } else {
            format!(
                "no custom attribute `{}` on {}",
                access.attribute,
                known.join(" / ")
            )
        },
        suggestion: closest(metadata, known[0], &access.attribute),
    })
}

/// The defined attribute nearest the written one, within `SUGGESTION_LIMIT`.
fn closest(metadata: &Metadata, type_id: &str, attribute: &str) -> Option<String> {
    metadata
        .attributes_of(type_id)?
        .keys()
        .map(|id| (distance(id, attribute), id))
        .filter(|(gap, _)| *gap <= SUGGESTION_LIMIT)
        .min_by_key(|(gap, _)| *gap)
        .map(|(_, id)| id.clone())
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, from) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, to) in b.iter().enumerate() {
            let substitution = prev[j] + usize::from(from != to);
            curr[j + 1] = substitution.min(prev[j + 1] + 1).min(curr[j] + 1);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<metadata>
    <type-extension type-id="Product">
        <custom-attribute-definitions>
            <attribute-definition attribute-id="season"><type>string</type></attribute-definition>
        </custom-attribute-definitions>
    </type-extension>
    <type-extension type-id="SitePreferences">
        <custom-attribute-definitions>
            <attribute-definition attribute-id="newsletterEnabled"><type>boolean</type></attribute-definition>
        </custom-attribute-definitions>
    </type-extension>
</metadata>
"#;

    fn metadata(test: &str) -> Metadata {
        let directory = std::env::temp_dir().join(format!("sfcc-meta-ref-{test}"));
        let _ = fs::create_dir_all(&directory);
        fs::write(directory.join("system-objecttype-extensions.xml"), SAMPLE).unwrap();
        Metadata::scan(&[directory])
    }

    fn findings(metadata: &Metadata, src: &str) -> Vec<Finding> {
        check_text(metadata, Path::new("app/cartridge/scripts/x.js"), src)
    }

    #[test]
    fn a_typo_on_a_known_type_is_broken_with_a_suggestion() {
        let found = findings(&metadata("typo"), "if (apiProduct.custom.seasson) {}");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "broken-custom-attribute");
        assert_eq!(found[0].suggestion.as_deref(), Some("season"));
    }

    #[test]
    fn a_defined_attribute_is_clean() {
        assert!(findings(&metadata("defined"), "product.custom.season").is_empty());
    }

    #[test]
    fn a_type_the_metadata_never_mentions_is_silent() {
        assert!(findings(&metadata("silent"), "order.custom.whatever").is_empty());
    }

    #[test]
    fn an_unknown_site_preference_is_broken() {
        let src = "Site.getCurrent().getCustomPreferenceValue('enableTurbo')";
        let found = findings(&metadata("pref"), src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "broken-site-preference");
    }

    #[test]
    fn a_defined_site_preference_is_clean() {
        let src = "getCustomPreferenceValue('newsletterEnabled')";
        assert!(findings(&metadata("pref-ok"), src).is_empty());
    }

    #[test]
    fn nothing_is_reported_without_metadata() {
        let empty = Metadata::scan(&[std::env::temp_dir().join("sfcc-meta-ref-no-such-dir")]);
        assert!(run(&[], &empty).is_empty());
        assert!(!empty.is_loaded());
    }
}
