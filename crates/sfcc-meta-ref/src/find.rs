//! `find`: every place a custom attribute is used. A pure code search over the
//! checkout — no metadata needed — so it answers even for an attribute the
//! working tree does not define.

use std::fs;
use std::process::ExitCode;

use isml_lsp::custom;

use crate::finding::Finding;
use crate::report;
use crate::scan;

pub fn run(name: &str, json: bool) -> ExitCode {
    let (type_filter, attribute) = match name.split_once('.') {
        Some((type_id, attribute)) => (Some(type_id), attribute),
        None => (None, name),
    };

    let mut uses = Vec::new();
    for file in &scan::targets(&[], false) {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        uses.extend(uses_in(
            &text,
            &file.display().to_string(),
            type_filter,
            attribute,
        ));
    }
    uses.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));

    if json {
        report::json(&uses);
    } else {
        report::found(&uses, name);
    }
    ExitCode::SUCCESS
}

fn uses_in(text: &str, file: &str, type_filter: Option<&str>, attribute: &str) -> Vec<Finding> {
    let mut uses = Vec::new();
    for (row, line) in text.lines().enumerate() {
        for access in custom::accesses(line)
            .into_iter()
            .chain(custom::preferences(line))
        {
            if access.attribute != attribute {
                continue;
            }
            if type_filter.is_some_and(|wanted| !access.types.contains(&wanted)) {
                continue;
            }
            uses.push(Finding {
                file: file.to_string(),
                line: row + 1,
                col: access.start + 1,
                rule: "use",
                message: format!("{}.{}", access.types.join(" / "), access.attribute),
                suggestion: None,
            });
        }
    }
    uses
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_attribute_by_name_across_receivers() {
        let src = "var a = apiProduct.custom.season;\nvar b = order.custom.season;";
        let found = uses_in(src, "x.js", None, "season");
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn a_type_qualifier_narrows_to_one_object() {
        let src = "apiProduct.custom.season; order.custom.season;";
        let found = uses_in(src, "x.js", Some("Product"), "season");
        assert_eq!(found.len(), 1);
        assert!(found[0].message.contains("Product"));
    }

    #[test]
    fn a_different_attribute_is_not_matched() {
        assert!(uses_in("product.custom.color;", "x.js", None, "season").is_empty());
    }
}
