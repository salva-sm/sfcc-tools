//! The rules. v1 ships three in-loop cost patterns; they share one scaffolding
//! (parse, loop detection, context, suppression) and differ only in which
//! `(class, method)` they match and how they phrase it.
//!
//! A rule fires on the *resolved* receiver type, not a name match: `isml_lsp`'s
//! `Types::of` tells us the thing before `.getProduct(...)` really is a
//! `dw.catalog.ProductMgr`, so a local `var ProductMgr = somethingElse` does not
//! trip it.

use std::collections::HashMap;
use std::path::Path;

use isml_lsp::js::{Parsed, Script};
use isml_lsp::types::Types;
use isml_lsp::workspace::Workspace;
use tree_sitter::Node;

use crate::finding::{Context, Finding, Severity};

/// A known-cost member call, and how to recognise, rank and phrase it.
struct Rule {
    id: &'static str,
    matches: fn(class: &str, method: &str) -> bool,
    /// Severity off the request path, and on it. Some patterns cost the same
    /// either way (a background write), others bite far harder in a storefront.
    base: Severity,
    storefront: Severity,
    message: fn(class: &str, method: &str) -> String,
    fix: &'static str,
}

const RULES: &[Rule] = &[
    Rule {
        id: "mgr-query-in-loop",
        matches: is_mgr_query,
        base: Severity::Warn,
        storefront: Severity::High,
        message: query_message,
        fix: "hoist the ids and run one batched query outside the loop, or page the work",
    },
    Rule {
        id: "service-call-in-loop",
        matches: is_service_call,
        base: Severity::Warn,
        storefront: Severity::High,
        message: service_message,
        fix: "batch the items into one request, or move the calls off the request thread",
    },
    Rule {
        id: "co-write-in-loop",
        matches: is_co_write,
        base: Severity::Warn,
        storefront: Severity::Warn,
        message: write_message,
        fix: "batch the writes and commit every N inside one Transaction",
    },
    Rule {
        id: "transaction-in-loop",
        matches: is_transaction,
        base: Severity::Info,
        storefront: Severity::Warn,
        message: transaction_message,
        fix: "wrap the loop in one Transaction, or commit in batches of N",
    },
];

/// Manager query methods that each round-trip to the platform; one per iteration
/// is one quota hit per iteration. Standard `dw.*` API only, so the rule means
/// the same thing in every SFCC checkout.
const MGR_QUERIES: &[(&str, &[&str])] = &[
    (
        "dw.catalog.ProductMgr",
        &[
            "getProduct",
            "queryAllSiteProducts",
            "queryProductsInCatalog",
        ],
    ),
    ("dw.catalog.CatalogMgr", &["getCategory"]),
    (
        "dw.catalog.StoreMgr",
        &[
            "getStore",
            "searchStoresByCoordinates",
            "searchStoresByPostalCode",
        ],
    ),
    ("dw.catalog.PriceBookMgr", &["getPriceBook"]),
    (
        "dw.order.OrderMgr",
        &[
            "getOrder",
            "searchOrder",
            "searchOrders",
            "queryOrder",
            "queryOrders",
        ],
    ),
    (
        "dw.customer.CustomerMgr",
        &[
            "getProfile",
            "getCustomerByLogin",
            "getCustomerByCustomerNumber",
            "queryProfiles",
            "searchProfiles",
        ],
    ),
    (
        "dw.object.CustomObjectMgr",
        &[
            "getCustomObject",
            "queryCustomObject",
            "queryCustomObjects",
            "getAllCustomObjects",
        ],
    ),
    ("dw.content.ContentMgr", &["getContent"]),
];

/// Array methods whose callback body is one loop iteration.
const ITER_METHODS: [&str; 8] = [
    "forEach", "map", "filter", "reduce", "some", "every", "find", "flatMap",
];

pub fn inspect(file: &Path, text: &str, workspace: &Workspace) -> Vec<Finding> {
    let Some(parsed) = Parsed::new(file, text) else {
        return Vec::new();
    };
    let script = parsed.script();
    let open = HashMap::new();
    let types = Types {
        script: &script,
        file,
        workspace,
        open: &open,
    };
    let context = classify(file);
    let lines: Vec<&str> = text.lines().collect();

    let mut findings = Vec::new();
    for &node in script.nodes() {
        if node.kind() != "call_expression" {
            continue;
        }
        let Some(callee) = node.child_by_field_name("function") else {
            continue;
        };
        if callee.kind() != "member_expression" {
            continue;
        }
        let (Some(object), Some(property)) = (
            callee.child_by_field_name("object"),
            callee.child_by_field_name("property"),
        ) else {
            continue;
        };
        let method = script.text(property);
        let Some(class) = types.of(object) else {
            continue;
        };

        // The loop walk is shared by every rule and costs a parent chain, so pay
        // it once, and only when some rule has already matched the call.
        let mut looped: Option<bool> = None;
        for rule in RULES {
            if !(rule.matches)(&class, method) {
                continue;
            }
            if !*looped.get_or_insert_with(|| in_loop(&script, node)) {
                continue;
            }
            let point = node.start_position();
            findings.push(Finding {
                file: file.display().to_string(),
                line: point.row + 1,
                col: point.column + 1,
                rule: rule.id,
                severity: severity(rule, context),
                context,
                message: (rule.message)(&class, method),
                fix: rule.fix,
                suppressed: suppressed(&lines, point.row, rule.id),
            });
        }
    }
    findings
}

fn severity(rule: &Rule, context: Context) -> Severity {
    match context {
        Context::Storefront => rule.storefront,
        _ => rule.base,
    }
}

fn is_mgr_query(class: &str, method: &str) -> bool {
    MGR_QUERIES
        .iter()
        .any(|(owner, methods)| *owner == class && methods.contains(&method))
}

fn is_service_call(class: &str, method: &str) -> bool {
    method == "call" && class.starts_with("dw.svc.")
}

fn is_co_write(class: &str, method: &str) -> bool {
    class == "dw.object.CustomObjectMgr"
        && matches!(method, "createCustomObject" | "removeCustomObject")
}

fn is_transaction(class: &str, method: &str) -> bool {
    class == "dw.system.Transaction" && matches!(method, "wrap" | "begin")
}

fn query_message(class: &str, method: &str) -> String {
    format!("{method} on {class} runs once per iteration of this loop")
}

fn service_message(_class: &str, _method: &str) -> String {
    "a service .call() runs once per iteration of this loop — one outbound request per item, on the request thread".to_string()
}

fn write_message(class: &str, method: &str) -> String {
    format!("{method} on {class} writes once per iteration of this loop")
}

fn transaction_message(_class: &str, method: &str) -> String {
    format!("Transaction.{method} opens a transaction once per iteration of this loop")
}

/// Walk ancestors until a loop or a function boundary. A plain function boundary
/// that is not an iterating callback stops the search — the call may run once,
/// not per iteration — which keeps the rules from crying wolf.
fn in_loop<'a>(script: &Script<'a>, node: Node<'a>) -> bool {
    let mut current = node;
    while let Some(parent) = script.parent(current) {
        match parent.kind() {
            "for_statement" | "for_in_statement" | "while_statement" | "do_statement" => {
                return true;
            }
            "function_declaration"
            | "function_expression"
            | "arrow_function"
            | "generator_function"
            | "generator_function_declaration"
            | "method_definition" => {
                return iter_callback(script, parent);
            }
            _ => {}
        }
        current = parent;
    }
    false
}

/// True when `func` is the callback argument of `arr.forEach(...)` and friends.
fn iter_callback<'a>(script: &Script<'a>, func: Node<'a>) -> bool {
    let Some(arguments) = script.parent(func) else {
        return false;
    };
    if arguments.kind() != "arguments" {
        return false;
    }
    let Some(call) = script.parent(arguments) else {
        return false;
    };
    let Some(callee) = call.child_by_field_name("function") else {
        return false;
    };
    if callee.kind() != "member_expression" {
        return false;
    }
    callee
        .child_by_field_name("property")
        .is_some_and(|property| ITER_METHODS.contains(&script.text(property)))
}

fn classify(file: &Path) -> Context {
    let path = file.to_string_lossy().replace('\\', "/");
    if path.contains("/controllers/") || path.contains("/templates/") || path.contains("/models/") {
        Context::Storefront
    } else if path.contains("/jobs/") || path.contains("steptypes") {
        Context::Job
    } else if path.contains("/hooks/") {
        Context::Hook
    } else {
        Context::Unknown
    }
}

/// A suppression sits on the line above the finding, or trails its own line, and
/// must carry `reason="..."`. Without a reason it is ignored — the finding still
/// reports — so nothing is silenced by an empty wave of the hand.
fn suppressed(lines: &[&str], row: usize, rule: &str) -> bool {
    let marker = format!("quota-guard:allow {rule}");
    let above = row.checked_sub(1).and_then(|r| lines.get(r)).copied();
    let same = lines.get(row).copied();
    [above, same].into_iter().flatten().any(|line| {
        line.split(&marker)
            .nth(1)
            .is_some_and(|rest| rest.contains("reason=\""))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(path: &str, src: &str) -> Vec<Finding> {
        inspect(Path::new(path), src, &Workspace::default())
    }

    #[test]
    fn query_inside_for_in_a_controller_is_high() {
        let src = r#"
var ProductMgr = require('dw/catalog/ProductMgr');
function run(ids) {
    for (var i = 0; i < ids.length; i++) {
        var p = ProductMgr.getProduct(ids[i]);
    }
}
"#;
        let found = findings("app/cartridge/controllers/Search.js", src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "mgr-query-in-loop");
        assert_eq!(found[0].severity, Severity::High);
    }

    #[test]
    fn query_inside_foreach_callback_is_flagged() {
        let src = r#"
var ProductMgr = require('dw/catalog/ProductMgr');
ids.forEach(function (id) {
    var p = ProductMgr.getProduct(id);
});
"#;
        let found = findings("app/cartridge/scripts/jobs/Sync.js", src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].severity, Severity::Warn);
    }

    #[test]
    fn query_outside_any_loop_is_clean() {
        let src = r#"
var ProductMgr = require('dw/catalog/ProductMgr');
var p = ProductMgr.getProduct('x');
"#;
        assert!(findings("app/cartridge/controllers/Home.js", src).is_empty());
    }

    #[test]
    fn a_reasoned_suppression_is_marked_not_dropped() {
        let src = r#"
var ProductMgr = require('dw/catalog/ProductMgr');
for (var i = 0; i < ids.length; i++) {
    // quota-guard:allow mgr-query-in-loop reason="bounded to 3 configured ids"
    var p = ProductMgr.getProduct(ids[i]);
}
"#;
        let found = findings("app/cartridge/controllers/Search.js", src);
        assert_eq!(found.len(), 1);
        assert!(found[0].suppressed);
    }

    #[test]
    fn service_call_by_variable_in_a_controller_is_high() {
        let src = r#"
var LocalServiceRegistry = require('dw/svc/LocalServiceRegistry');
function run(ids) {
    var svc = LocalServiceRegistry.createService('my.service', {});
    for (var i = 0; i < ids.length; i++) {
        svc.call(ids[i]);
    }
}
"#;
        let found = findings("app/cartridge/controllers/Pay.js", src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "service-call-in-loop");
        assert_eq!(found[0].severity, Severity::High);
    }

    #[test]
    fn chained_service_call_in_a_job_is_warn() {
        let src = r#"
var LocalServiceRegistry = require('dw/svc/LocalServiceRegistry');
ids.forEach(function (id) {
    LocalServiceRegistry.createService('my.service', {}).call(id);
});
"#;
        let found = findings("app/cartridge/scripts/jobs/Push.js", src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "service-call-in-loop");
        assert_eq!(found[0].severity, Severity::Warn);
    }

    #[test]
    fn transaction_per_iteration_in_a_job_is_info() {
        let src = r#"
var Transaction = require('dw/system/Transaction');
items.forEach(function (item) {
    Transaction.wrap(function () {
        item.save();
    });
});
"#;
        let found = findings("app/cartridge/scripts/jobs/Save.js", src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "transaction-in-loop");
        assert_eq!(found[0].severity, Severity::Info);
    }

    #[test]
    fn custom_object_write_in_loop_stays_warn_even_in_storefront() {
        let src = r#"
var CustomObjectMgr = require('dw/object/CustomObjectMgr');
for (var i = 0; i < items.length; i++) {
    CustomObjectMgr.createCustomObject('Audit', items[i]);
}
"#;
        let found = findings("app/cartridge/controllers/Track.js", src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "co-write-in-loop");
        assert_eq!(found[0].severity, Severity::Warn);
    }
}
