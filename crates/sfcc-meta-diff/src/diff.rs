//! The destructive changes between base and head: a deletion, an incompatible
//! type change, a newly mandatory flag, or a dropped enum value — each breaks
//! existing data or the code that reads it. Additions and widenings pass.

use isml_lsp::metadata::Metadata;

use crate::finding::Finding;

pub fn destructive(base: &Metadata, head: &Metadata) -> Vec<Finding> {
    let mut findings = Vec::new();
    for type_id in base.type_ids() {
        let Some(attributes) = base.attributes_of(type_id) else {
            continue;
        };
        for (attribute, before) in attributes {
            let at = (type_id, attribute.as_str());
            let Some(after) = head.attribute(type_id, attribute) else {
                // A type the head dropped entirely is a bigger, deliberate act; only
                // a missing attribute on a type the head still extends is flagged.
                if head.knows(type_id) {
                    findings.push(finding(
                        at,
                        "attribute-deleted",
                        format!(
                            "{type_id}.{attribute} was removed; data and code that use it break"
                        ),
                    ));
                }
                continue;
            };

            if before.value_type != after.value_type {
                findings.push(finding(
                    at,
                    "type-changed",
                    format!(
                        "{type_id}.{attribute} changed type from {} to {}",
                        kind(before.value_type.as_deref()),
                        kind(after.value_type.as_deref()),
                    ),
                ));
            }
            if !before.mandatory && after.mandatory {
                findings.push(finding(
                    at,
                    "now-mandatory",
                    format!(
                        "{type_id}.{attribute} became mandatory; records without it break on edit"
                    ),
                ));
            }
            let dropped = before
                .values
                .iter()
                .filter(|value| !after.values.contains(value))
                .count();
            if dropped > 0 {
                findings.push(finding(
                    at,
                    "enum-value-removed",
                    format!("{type_id}.{attribute} dropped {dropped} enum value(s); data holding them becomes invalid"),
                ));
            }
        }
    }
    findings.sort_by(|a, b| {
        a.type_id
            .cmp(&b.type_id)
            .then(a.attribute.cmp(&b.attribute))
            .then(a.rule.cmp(b.rule))
    });
    findings
}

fn finding(at: (&str, &str), rule: &'static str, message: String) -> Finding {
    Finding {
        rule,
        type_id: at.0.to_string(),
        attribute: at.1.to_string(),
        message,
    }
}

fn kind(value_type: Option<&str>) -> &str {
    value_type.unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn metadata(test: &str, attributes: &str) -> Metadata {
        let xml = format!(
            "<metadata><type-extension type-id=\"Product\"><custom-attribute-definitions>{attributes}</custom-attribute-definitions></type-extension></metadata>"
        );
        let directory = std::env::temp_dir().join(format!("sfcc-meta-diff-{test}"));
        let _ = fs::create_dir_all(&directory);
        fs::write(directory.join("system-objecttype-extensions.xml"), xml).unwrap();
        Metadata::scan(&[directory])
    }

    const SEASON: &str =
        r#"<attribute-definition attribute-id="season"><type>string</type></attribute-definition>"#;

    #[test]
    fn a_deleted_attribute_is_destructive() {
        let base = metadata(
            "del-base",
            &format!(
                "{SEASON}<attribute-definition attribute-id=\"legacyFlag\"><type>boolean</type></attribute-definition>"
            ),
        );
        let head = metadata("del-head", SEASON);
        let found = destructive(&base, &head);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "attribute-deleted");
        assert_eq!(found[0].attribute, "legacyFlag");
    }

    #[test]
    fn an_incompatible_type_change_is_destructive() {
        let base = metadata("type-base", SEASON);
        let head = metadata(
            "type-head",
            r#"<attribute-definition attribute-id="season"><type>int</type></attribute-definition>"#,
        );
        let found = destructive(&base, &head);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "type-changed");
    }

    #[test]
    fn a_newly_mandatory_attribute_is_destructive() {
        let base = metadata(
            "mand-base",
            r#"<attribute-definition attribute-id="season"><type>string</type><mandatory-flag>false</mandatory-flag></attribute-definition>"#,
        );
        let head = metadata(
            "mand-head",
            r#"<attribute-definition attribute-id="season"><type>string</type><mandatory-flag>true</mandatory-flag></attribute-definition>"#,
        );
        assert!(
            destructive(&base, &head)
                .iter()
                .any(|f| f.rule == "now-mandatory")
        );
    }

    #[test]
    fn a_dropped_enum_value_is_destructive() {
        let base = metadata(
            "enum-base",
            r#"<attribute-definition attribute-id="season"><type>enum-of-string</type><value-definitions><value-definition><value>A</value></value-definition><value-definition><value>B</value></value-definition></value-definitions></attribute-definition>"#,
        );
        let head = metadata(
            "enum-head",
            r#"<attribute-definition attribute-id="season"><type>enum-of-string</type><value-definitions><value-definition><value>A</value></value-definition></value-definitions></attribute-definition>"#,
        );
        assert!(
            destructive(&base, &head)
                .iter()
                .any(|f| f.rule == "enum-value-removed")
        );
    }

    #[test]
    fn an_added_attribute_is_not_destructive() {
        let base = metadata("add-base", SEASON);
        let head = metadata(
            "add-head",
            &format!(
                "{SEASON}<attribute-definition attribute-id=\"fresh\"><type>string</type></attribute-definition>"
            ),
        );
        assert!(destructive(&base, &head).is_empty());
    }
}
