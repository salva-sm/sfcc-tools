//! `remote-include-in-loop`, the one rule that lives in the markup. `<isinclude
//! url=...>` and `<iscomponent ...>` each fire a full subrequest; inside an
//! `<isloop>` that is one per item.
//!
//! The `isml_lsp` parser blanks markup to read a template's JavaScript, so the
//! tags are gone by the time an AST exists. This is a small, self-contained tag
//! scanner instead: it respects quoted attribute values when it looks for a
//! tag's end, skips `<iscomment>` bodies, and tracks `<isloop>` nesting.

use std::path::Path;

use crate::finding::{Context, Finding, Severity};
use crate::rules::suppressed;

const RULE: &str = "remote-include-in-loop";
const MESSAGE: &str = "a remote include runs a full subrequest once per iteration of this loop";
const FIX: &str = "move the include out of the loop, or render the items in one included template";

pub fn inspect(file: &Path, text: &str) -> Vec<Finding> {
    let scan = Scan {
        file,
        text,
        context: Context::of(file),
        lines: text.lines().collect(),
    };
    let mut findings = Vec::new();
    let mut depth = 0usize;
    let mut pos = 0;

    while let Some(lt) = text[pos..].find('<') {
        let open = pos + lt;
        let Some(end) = tag_end(&text[open + 1..]) else {
            break;
        };
        let inner = &text[open + 1..open + 1 + end];
        pos = open + 1 + end + 1;

        let tag = Tag::parse(inner);
        match tag.name.as_str() {
            "iscomment" if tag.opens() => {
                pos += close_of("iscomment", &text[pos..]).unwrap_or(text.len() - pos);
            }
            "isloop" if tag.closing => depth = depth.saturating_sub(1),
            "isloop" if !tag.self_closed => depth += 1,
            "isinclude" if !tag.closing && depth > 0 && tag.has("url") => {
                findings.push(scan.finding(open));
            }
            "iscomponent" if !tag.closing && depth > 0 => {
                findings.push(scan.finding(open));
            }
            _ => {}
        }
    }
    findings
}

struct Scan<'s> {
    file: &'s Path,
    text: &'s str,
    context: Context,
    lines: Vec<&'s str>,
}

impl Scan<'_> {
    fn finding(&self, offset: usize) -> Finding {
        let row = self.text[..offset].bytes().filter(|&b| b == b'\n').count();
        let line_start = self.text[..offset].rfind('\n').map_or(0, |n| n + 1);
        Finding {
            file: self.file.display().to_string(),
            line: row + 1,
            col: offset - line_start + 1,
            rule: RULE,
            severity: if self.context == Context::Storefront {
                Severity::High
            } else {
                Severity::Warn
            },
            context: self.context,
            message: MESSAGE.to_string(),
            fix: FIX,
            suppressed: suppressed(&self.lines, row, RULE),
        }
    }
}

struct Tag {
    name: String,
    closing: bool,
    self_closed: bool,
    inner: String,
}

impl Tag {
    fn parse(inner: &str) -> Tag {
        let trimmed = inner.trim();
        let closing = trimmed.starts_with('/');
        let body = trimmed.trim_start_matches('/').trim_start();
        Tag {
            name: body
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase(),
            closing,
            self_closed: !closing && trimmed.ends_with('/'),
            inner: inner.to_ascii_lowercase(),
        }
    }

    fn opens(&self) -> bool {
        !self.closing && !self.self_closed
    }

    /// The attribute is named (preceded by space, followed by `=`), not merely a
    /// substring — so `urlencode=` and a value that contains `url` do not count.
    fn has(&self, attribute: &str) -> bool {
        let mut from = 0;
        while let Some(offset) = self.inner[from..].find(attribute) {
            let at = from + offset;
            let spaced = at > 0 && self.inner.as_bytes()[at - 1].is_ascii_whitespace();
            if spaced
                && self.inner[at + attribute.len()..]
                    .trim_start()
                    .starts_with('=')
            {
                return true;
            }
            from = at + attribute.len();
        }
        false
    }
}

/// The index of the `>` that ends a tag, skipping any `>` inside a quoted value.
fn tag_end(after: &str) -> Option<usize> {
    let bytes = after.as_bytes();
    let mut quote = None;
    for (index, &byte) in bytes.iter().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(index),
            None => {}
        }
    }
    None
}

/// How far past the start of `rest` the matching `</name>` ends.
fn close_of(name: &str, rest: &str) -> Option<usize> {
    let lower = rest.to_ascii_lowercase();
    let start = lower.find(&format!("</{name}"))?;
    let end = rest[start..].find('>')?;
    Some(start + end + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(src: &str) -> Vec<Finding> {
        inspect(Path::new("app/cartridge/templates/default/grid.isml"), src)
    }

    #[test]
    fn remote_include_inside_isloop_is_high() {
        let src = r#"
<isloop items="${pdict.products}" var="product">
    <isinclude url="${URLUtils.url('Tile-Show', 'pid', product.ID)}"/>
</isloop>
"#;
        let found = findings(src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "remote-include-in-loop");
        assert_eq!(found[0].severity, Severity::High);
    }

    #[test]
    fn a_local_template_include_in_a_loop_is_clean() {
        let src = r#"
<isloop items="${pdict.products}" var="product">
    <isinclude template="product/tile"/>
</isloop>
"#;
        assert!(findings(src).is_empty());
    }

    #[test]
    fn a_remote_include_outside_any_loop_is_clean() {
        let src = r#"<isinclude url="${URLUtils.url('Header-Show')}"/>"#;
        assert!(findings(src).is_empty());
    }

    #[test]
    fn iscomponent_inside_isloop_is_flagged() {
        let src = r#"
<isloop items="${slots}" var="slot">
    <iscomponent pipeline="Slot-Render" slotid="${slot.id}"/>
</isloop>
"#;
        let found = findings(src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "remote-include-in-loop");
    }

    #[test]
    fn a_tag_inside_iscomment_does_not_count() {
        let src = r#"
<isloop items="${products}" var="p">
    <iscomment><isinclude url="${URLUtils.url('Old')}"/></iscomment>
    <isinclude template="product/tile"/>
</isloop>
"#;
        assert!(findings(src).is_empty());
    }

    #[test]
    fn nested_loops_still_see_the_include_as_looped() {
        let src = r#"
<isloop items="${categories}" var="category">
    <isloop items="${category.products}" var="product">
        <isinclude url="${URLUtils.url('Tile-Show')}"/>
    </isloop>
</isloop>
"#;
        assert_eq!(findings(src).len(), 1);
    }

    #[test]
    fn a_reasoned_suppression_marks_the_remote_include() {
        let src = r#"
<isloop items="${products}" var="p">
    <iscomment>quota-guard:allow remote-include-in-loop reason="cached fragment, 3 items max"</iscomment>
    <isinclude url="${URLUtils.url('Tile-Show')}"/>
</isloop>
"#;
        let found = findings(src);
        assert_eq!(found.len(), 1);
        assert!(found[0].suppressed);
    }
}
