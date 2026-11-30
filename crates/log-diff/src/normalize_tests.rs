use super::*;
use sfcc_core::logs::parse_entries;

fn one(file: &str, text: &str) -> Signature {
    let entries = parse_entries(file, text);
    assert_eq!(entries.len(), 1, "the fixture is one record");
    signature(&entries[0])
}

const WRAPPED: &str = concat!(
    "[2026-09-22 21:38:04.112 GMT] ERROR PipelineCallServlet|157318437|Sites-AcmeEU-Site|Checkout-Begin|PipelineCall|t1ZZ-bCbTd custom.checkout [] ",
    "Error while executing script 'app_acme/cartridge/controllers/Checkout.js': Wrapped com.demandware.beehive.core.capi.pipeline.PipelineExecutionException: ",
    "TypeError: Cannot read property \"shipments\" from null (app_acme/cartridge/scripts/checkout/CheckoutServices.js#214)\n",
    "\tat app_acme/cartridge/scripts/checkout/CheckoutServices.js:214 (validateBasket)\n",
    "\tat app_acme/cartridge/controllers/Checkout.js:88 (anonymous)\n",
    "\tat modules/server/route.js:83 (next)\n",
    "System Information\n",
    "------------------\n",
    "RequestID: bf2c1a9e7d1d4c0c8a5c3f35e1\n",
    "customer: jane.doe@example.com\n",
);

#[test]
fn reads_what_failed_and_where() {
    let signature = one("error-blade1-4-appserver-20260922.log", WRAPPED);

    assert_eq!(signature.label, "error");
    assert_eq!(signature.exception_class.as_deref(), Some("TypeError"));
    assert_eq!(
        signature.location.as_deref(),
        Some("app_acme/cartridge/scripts/checkout/CheckoutServices.js:214")
    );
    assert_eq!(signature.frames.len(), 3);
    assert_eq!(signature.id.len(), 16);
}

#[test]
fn the_thread_keeps_the_site_and_the_controller_but_not_the_session() {
    let signature = one("error-blade1-20260922.log", WRAPPED);

    assert!(
        signature
            .message
            .starts_with("ERROR PipelineCallServlet|Sites-AcmeEU-Site|Checkout-Begin|PipelineCall custom.checkout"),
        "{}",
        signature.message
    );
    assert!(!signature.message.contains("157318437"));
    assert!(!signature.message.contains("t1ZZ-bCbTd"));
}

#[test]
fn the_session_and_request_after_the_category_are_not_the_failure() {
    let record = |session: &str, request: &str| {
        one(
            "warn-blade1-20260922.log",
            &format!(
                "[2026-09-22 10:00:00.000 GMT] WARN PipelineCallServlet|1|Sites-X-Site|Page-IncludeFooter|PipelineCall|abc system.core Sites-X-Site STOREFRONT {session} {request} 5361824311231047680 - core.ISML_CustomTagNotDeclared (iskebform)
"
            ),
        )
    };
    let one_session = record("mpsWkpQgnP", "RnB1_2a3b4c5d6-0-00");
    let another = record("WvITUB_rxi", "Qx9z_7f8e9d0c1-0-00");
    let job = record("5", "Qx9z_7f8e9d0c1-0-00");

    assert_eq!(one_session.id, another.id);
    assert_eq!(one_session.id, job.id);
    assert!(
        one_session.message.contains(
            "Sites-X-Site STOREFRONT <session> <request> <n> - core.ISML_CustomTagNotDeclared"
        ),
        "{}",
        one_session.message
    );
}

#[test]
fn a_thread_without_segments_loses_its_session_too() {
    let record = |session: &str| {
        one(
            "error-blade1-20260922.log",
            &format!(
                "[2026-09-22 10:00:00.000 GMT] ERROR http-nio-10.0.0.1-8443-exec-7 com.demandware.am.client.oidc.Callback - BUSINESSMGR {session} Qx9z_7f8e9d0c1-0-00 5361824311231047680 - Error while handling the authorization callback
"
            ),
        )
    };
    assert_eq!(record("dldMQwzdCQ").id, record("ttGAUIUViM").id);
    assert!(
        record("dldMQwzdCQ")
            .message
            .contains("- BUSINESSMGR <session> <request> <n> - Error while handling"),
        "{}",
        record("dldMQwzdCQ").message
    );
}

#[test]
fn the_request_dump_after_the_stack_never_reaches_the_signature() {
    let signature = one("error-blade1-20260922.log", WRAPPED);
    let example = signature.example();

    assert!(!example.contains("jane.doe"));
    assert!(!example.contains("RequestID"));
}

#[test]
fn another_occurrence_of_the_same_failure_has_the_same_signature() {
    let again = WRAPPED
        .replace("21:38:04.112", "23:01:59.870")
        .replace("157318437", "99102")
        .replace("t1ZZ-bCbTd", "Qp7s-xxYzA");

    assert_eq!(
        one("error-blade1-20260922.log", WRAPPED).id,
        one("error-blade2-20260923.log", &again).id
    );
}

#[test]
fn moving_lines_around_in_the_file_keeps_the_signature() {
    let shifted = WRAPPED.replace("#214", "#230").replace(":214", ":230");

    let before = one("error-blade1-20260922.log", WRAPPED);
    let after = one("error-blade1-20260922.log", &shifted);

    assert_eq!(before.id, after.id);
    assert_ne!(before.location, after.location);
}

#[test]
fn a_different_function_is_a_different_failure() {
    let elsewhere = WRAPPED.replace("(validateBasket)", "(calculateTotals)");

    assert_ne!(
        one("error-blade1-20260922.log", WRAPPED).id,
        one("error-blade1-20260922.log", &elsewhere).id
    );
}

#[test]
fn the_level_is_part_of_the_signature() {
    assert_ne!(
        one("error-blade1-20260922.log", WRAPPED).id,
        one("customerror-blade1-20260922.log", WRAPPED).id
    );
}

#[test]
fn scrubs_ids_order_numbers_and_personal_data() {
    let scrubbed = scrub(
        "Order 00012345 for jane.doe@example.com failed: product M0E20000000DZA0 \
         at 12.99 EUR, basket 3f2a7c1e-5b8d-4c1e-9a7f-2b6c8d9e0f1a from 10.2.3.4 \
         (dwsid=Zx9-abc_DEF) Authorization: Bearer eyJhbGciOiJIUzI1NiJ9",
    );

    for leaked in [
        "00012345",
        "jane.doe",
        "M0E20000000DZA0",
        "12.99",
        "3f2a7c1e",
        "10.2.3.4",
        "Zx9-abc_DEF",
        "eyJhbGciOiJIUzI1NiJ9",
    ] {
        assert!(!scrubbed.contains(leaked), "{leaked} survived: {scrubbed}");
    }
    assert!(
        scrubbed.contains("Order <n> for <email> failed"),
        "{scrubbed}"
    );
}

#[test]
fn keeps_what_makes_a_message_mean_something() {
    let scrubbed = scrub(
        "HTTP 404 calling service int_payment.http.psp: Cannot read property \"ID\" of undefined in app_acme_v2/cartridge/scripts/x.js",
    );

    assert!(scrubbed.contains("HTTP 404"));
    assert!(scrubbed.contains("\"ID\""));
    assert!(scrubbed.contains("app_acme_v2/cartridge/scripts/x.js"));
}

#[test]
fn a_url_keeps_its_host_and_path_but_not_its_query() {
    let scrubbed =
        scrub("GET https://api.example.com/v1/orders/00098765?token=abc123&email=a@b.com failed");

    assert_eq!(scrubbed, "GET https://api.example.com/v1/orders/<n> failed");
}

#[test]
fn a_record_without_a_stack_is_placed_by_the_script_its_message_names() {
    let signature = one(
        "customerror-blade1-20260922.log",
        "[2026-09-22 10:00:00.000 GMT] ERROR PipelineCallServlet|1|Sites-X-Site|Cart-Show|PipelineCall|abc custom.cart [] \
         Wrapped java.lang.NullPointerException (app_x/cartridge/scripts/cart/cartHelpers.js#51)",
    );

    assert_eq!(
        signature.exception_class.as_deref(),
        Some("NullPointerException")
    );
    assert_eq!(
        signature.location.as_deref(),
        Some("app_x/cartridge/scripts/cart/cartHelpers.js:51")
    );
}

#[test]
fn a_line_that_is_not_a_record_header_is_still_signed() {
    let signature = one(
        "error-blade1-20260922.log",
        "\tat modules/server/route.js:83",
    );
    assert_eq!(signature.id.len(), 16);
}

#[test]
fn an_expression_in_a_template_is_placed_at_the_template_not_at_render_js() {
    let wrapper = one(
        "error-blade1-20260922.log",
        "[2026-09-22 10:00:00.000 GMT] ERROR PipelineCallServlet|1|Sites-X-Site|Account-EditProfile|PipelineCall|abc org.apache.jsp._x.cartridges._y.default_.account._z Sites-X-Site STOREFRONT a b 1 - Error in template script.\n\
         \tat [Template:account/editProfileForm:${pdict.profileForm.customer.base.apply.htmlName}]:1\n\
         \tat modules/server/render.js:22 (template)\n\
         \tat modules/server/render.js:102 (anonymous)\n",
    );
    assert_eq!(
        wrapper.location.as_deref(),
        Some("account/editProfileForm.isml")
    );

    let cause = one(
        "customerror-blade1-20260922.log",
        "[2026-09-22 10:00:00.000 GMT] ERROR PipelineCallServlet|1|Sites-X-Site|Search-Show|PipelineCall|abc custom.isml [] TypeError: Cannot read property \"isCategorySearch\" from null\n\
         \tat [Template:/search/searchResultsNoDecorator:${pdict.productSearch.isCategorySearch ? 'a' : 'b'}]:1\n\
         \tat modules/server/render.js:22 (template)\n",
    );
    assert_eq!(
        cause.location.as_deref(),
        Some("search/searchResultsNoDecorator.isml")
    );
}

fn in_template(thread: &str) -> String {
    format!(
        "[2026-09-29 10:00:00.000 GMT] ERROR {thread} custom.isml [] TypeError: Cannot read property \"ID\" from null ([Template:common/layout/page:${{pdict.category.ID}}]#1)\n\tat [Template:common/layout/page:${{pdict.category.ID}}]:1\n\tat modules/server/render.js:22 (template)\n"
    )
}

#[test]
fn one_failure_is_one_signature_on_every_site_and_controller() {
    let cart = one(
        "customerror-blade1-20260929.log",
        &in_template("PipelineCallServlet|12|Sites-acme_na-Site|Cart-Show|PipelineCall|abc"),
    );
    let product = one(
        "customerror-blade2-20260929.log",
        &in_template("PipelineCallServlet|98|Sites-brand_two-Site|Product-Show|PipelineCall|xyz"),
    );

    assert_eq!(cart.id, product.id);
    assert_eq!(cart.site.as_deref(), Some("acme_na"));
    assert_eq!(cart.controller.as_deref(), Some("Cart-Show"));
    assert_eq!(product.site.as_deref(), Some("brand_two"));
    assert_eq!(product.controller.as_deref(), Some("Product-Show"));
}

#[test]
fn the_filter_repeating_a_failure_is_the_same_failure() {
    let first = one(
        "customerror-blade1-20260929.log",
        &in_template("PipelineCallServlet|12|Sites-acme_na-Site|Cart-Show|PipelineCall|abc"),
    );
    let repeated = one(
        "customerror-blade1-20260929.log",
        &in_template("RepeatedMessageSuppressingFilter-Thread").replace(
            "[] TypeError",
            "[] The following message was generated more than 10 times within the last 180 seconds. It will be suppressed for 180 seconds: TypeError",
        ),
    );

    assert_eq!(first.id, repeated.id);
    assert_eq!(repeated.controller, None);
}

#[test]
fn a_system_record_loses_its_site_and_session_columns_too() {
    let system = |thread: &str, context: &str| {
        one(
            "error-blade1-20260929.log",
            &format!(
                "[2026-09-29 10:00:00.000 GMT] ERROR {thread} org.apache.jsp.x.default_.common.layout.page {context} - Error in template script.\n"
            ),
        )
    };
    let storefront = system(
        "PipelineCallServlet|12|Sites-acme_na-Site|Cart-Show|PipelineCall|abc",
        "Sites-acme_na-Site STOREFRONT sessionid123abc requestid456def 5361824311231047680",
    );
    let repeated = system("RepeatedMessageSuppressingFilter-Thread", "- - - - -");

    assert_eq!(storefront.id, repeated.id);
    // Another template is another failure.
    let other = one(
        "error-blade1-20260929.log",
        "[2026-09-29 10:00:00.000 GMT] ERROR PipelineCallServlet|12|Sites-acme_na-Site|Cart-Show|PipelineCall|abc org.apache.jsp.x.default_.cart.cart Sites-acme_na-Site STOREFRONT s r 1 - Error in template script.\n",
    );
    assert_ne!(storefront.id, other.id);
}

#[test]
fn a_doubled_at_is_still_an_email() {
    let scrubbed = scrub("custom object ID: -- jane.doe@@gmail.com 7 error: boom");
    assert!(!scrubbed.contains("jane"), "{scrubbed}");
    assert!(scrubbed.contains("<email>"), "{scrubbed}");
}

#[test]
fn the_locale_and_the_template_line_are_not_the_failure() {
    let warning = |locale: &str, line: u32| {
        one(
            "warn-blade1-20260929.log",
            &format!(
                "[2026-09-29 10:00:00.000 GMT] WARN PipelineCallServlet|1|Sites-acme-Site|Search-Show|PipelineCall|x com.demandware.X Sites-acme-Site STOREFRONT s r 1 - core.ISML_CustomTagNotDeclared (isitem, org.apache.jsp.a.default_.header, {line}) context id={locale}\n"
            ),
        )
    };
    assert_eq!(warning("en_FR", 46).id, warning("en_US", 47).id);
}

#[test]
fn a_compiled_template_names_its_cartridge() {
    let scrubbed = scrub(
        "org.apache.jsp._005fapp_005fcommon_005feu_005facme.cartridges.app_005fcommon_005feu_005facme.default_.common.layout.page_jsp",
    );
    assert!(
        scrubbed.contains("cartridges.app_common_eu_acme.default_"),
        "{scrubbed}"
    );
}

const VOUCHER: &str = "[2026-09-30 10:00:00.000 GMT] WARN ShopAPIServlet|1|/servlet/s/acme_fr/dw/shop/v23_2/orders/GE12345678/payment_instruments/0123456789abcdef0123456789 custom.voucherRedeem [] Loyalty voucher \"ABCDEFGH\" no longer reserved at placeOrder. Failing order GE12345678.\n";

#[test]
fn the_order_number_and_the_voucher_code_are_not_the_failure() {
    let signature = one("custom-voucherRedeem-blade1-20260930.log", VOUCHER);
    assert!(
        signature.message.ends_with(
            "/orders/<orderNumber>/payment_instruments/0123456789abcdef0123456789 custom.voucherRedeem [] Loyalty voucher \"<voucherCode>\" no longer reserved at placeOrder. Failing order <orderNumber>."
        ),
        "{}",
        signature.message
    );
    let other = one(
        "custom-voucherRedeem-blade1-20260930.log",
        &VOUCHER
            .replace("GE12345678", "GNA12345678")
            .replace("ABCDEFGH", "QRQTLLNX"),
    );
    assert_eq!(signature.id, other.id);
}

#[test]
fn the_orders_it_failed_are_kept_apart() {
    assert_eq!(
        one("custom-voucherRedeem-blade1-20260930.log", VOUCHER).orders,
        ["GE12345678"]
    );
    assert!(one("error-blade1-20260922.log", WRAPPED).orders.is_empty());
}

#[test]
fn naming_the_order_number_keeps_the_id_it_had() {
    let before = "WARN ShopAPIServlet custom.voucherRedeem [] Loyalty voucher \"<voucherCode>\" no longer reserved at placeOrder. Failing order <id>.";
    assert_eq!(
        without_positions(&before.replace("<id>", "<orderNumber>")),
        without_positions(before)
    );
}

// The fixtures below are synthetic: this repo is public, so every path, cookie, address and id
// is invented. Only the shape of the message - the token that varies - is what the test asserts.

const REDIRECT: &str = "[2026-10-01 12:00:00.000 GMT] ERROR PipelineCallServlet|1|Sites-demo-Site|Default-Start|PipelineCall|abc com.demandware.core.RedirectFilter Sites-demo-Site STOREFRONT mpsWkpQgnP RnB1_2a3b-0-00 1 - Redirect loop for request path '/en-us/shoes/sneakers' detected.\n";

#[test]
fn a_redirect_loop_is_one_signature_whatever_the_path() {
    let signature = one("error-blade1-20261001.log", REDIRECT);
    assert!(
        signature
            .message
            .contains("Redirect loop for request path '<path>' detected."),
        "{}",
        signature.message
    );
    let other = one(
        "error-blade1-20261001.log",
        &REDIRECT.replace("/en-us/shoes/sneakers", "/fr-fr/sacs/pochettes-12345"),
    );
    assert_eq!(signature.id, other.id);
    let apostrophe = one(
        "error-blade1-20261001.log",
        &REDIRECT.replace(
            "/en-us/shoes/sneakers",
            "/tr/sutyen'lar-kahverengi/x.html?gclid=abc",
        ),
    );
    assert_eq!(signature.id, apostrophe.id);
}

const GDPR_DELETE: &str = concat!(
    "[2026-11-16 03:00:00.000 GMT] WARN SystemJobThread|sfcc-create-customer-deletion-logs|MergeGDPRLogFiles ",
    "com.demandware.component.transaction.customer.CustomerGDPRServiceImpl Sites-Site JOB aBcDeFgHiJ kLmNoP 7 - ",
    "Deleting GDPR log, request, or response file ",
    "[/remote/bdzv/bdzv_prd/sharedata/transfer/cquotient/2026_10_29-ac6FuTBtiKfasb08tgvJNRk1OF-Sites-guess-Site.map] ",
    "which is older than 14 days\n",
);

#[test]
fn a_deleted_file_is_one_signature_whatever_its_name() {
    let signature = one("warn-blade1-20261116.log", GDPR_DELETE);
    assert!(
        signature
            .message
            .contains("file [<path>] which is older than"),
        "{}",
        signature.message
    );
    let other = one(
        "warn-blade1-20261116.log",
        &GDPR_DELETE.replace(
            "2026_10_29-ac6FuTBtiKfasb08tgvJNRk1OF-Sites-guess-Site.map",
            "2026_11_01-ZZ9plB8f0Qw1xT2yU3vW4nMk5L-Sites-guess_na-Site.map",
        ),
    );
    assert_eq!(signature.id, other.id);
}

const TAX_REPAIR: &str = concat!(
    "[2026-11-16 10:00:00.000 GMT] ERROR PipelineCallServlet|1|Sites-guess-Site|Cart-Show|PipelineCall|abc ",
    "custom.basketTaxRepair [] Basket bcAbCdEf12 had no tax total. Repaired: false, product tax classes ",
    "synced: false. Line items: Danya satchel taxClass=NONE taxRate=null | Steel mesh watch taxClass=RGL taxRate=0\n",
);

#[test]
fn a_basket_tax_repair_is_one_signature_whatever_the_cart_held() {
    let signature = one("customerror-blade1-20261116.log", TAX_REPAIR);
    assert!(
        signature.message.contains("Line items: <items>"),
        "{}",
        signature.message
    );
    let other = one(
        "customerror-blade1-20261116.log",
        &TAX_REPAIR.replace(
            "Danya satchel taxClass=NONE taxRate=null | Steel mesh watch taxClass=RGL taxRate=0",
            "Lindsey Satchel-Tasche taxClass=RGL taxRate=0 | Allegra Schluesselanhaenger taxClass=RGL taxRate=0",
        ),
    );
    assert_eq!(signature.id, other.id);
}

#[test]
fn a_batch_of_redirect_loops_aggregates_into_one_finding() {
    let text = [
        REDIRECT.to_string(),
        REDIRECT
            .replace("/en-us/shoes/sneakers", "/fr-fr/sacs")
            .replace("Default-Start", "Search-Show"),
        REDIRECT.replace("/en-us/shoes/sneakers", "/de-de/schuhe"),
    ]
    .concat();

    let entries = parse_entries("error-blade1-20261001.log", &text);
    let found = crate::finding::findings(&entries);

    assert_eq!(found.len(), 1, "every path is the one failure");
    assert_eq!(found[0].count, 3);
    assert_eq!(found[0].sites.get("demo"), Some(&3));
    assert_eq!(found[0].controllers.get("Default-Start"), Some(&2));
    assert_eq!(found[0].controllers.get("Search-Show"), Some(&1));
}

const LAST_MODIFIED: &str = "[2026-10-01 12:00:00.000 GMT] ERROR PipelineCallServlet|1|Sites-demo-Site|Order-Confirm|PipelineCall|abc custom.orderUpdate [] Cannot set property \"lastModifiedDate\" of undefined to \"09/19/2026 01:02:37\"\n";

#[test]
fn a_quoted_value_after_to_varies_but_the_property_name_stays() {
    let signature = one("customerror-blade1-20261001.log", LAST_MODIFIED);
    assert!(
        signature
            .message
            .contains("property \"lastModifiedDate\" of undefined to \"<value>\""),
        "{}",
        signature.message
    );
    let other = one(
        "customerror-blade1-20261001.log",
        &LAST_MODIFIED.replace("09/19/2026 01:02:37", "12/31/2026 23:59:59"),
    );
    assert_eq!(signature.id, other.id);
}

const MEMCACHED: &str = "[2026-10-01 12:00:00.000 GMT] WARN SystemJobThread|12 com.demandware.Memcached Sites-demo-Site STOREFRONT mpsWkpQgnP RnB1_2a3b-0-00 5361824311231047680 - Closing, and reopening {QA sa=/10.0.0.1:49201, #Rops=152, #Wops=7, #iq=0, topRop=null}\n";

#[test]
fn a_memcached_stats_block_collapses_to_one_signature() {
    let signature = one("warn-blade1-20261001.log", MEMCACHED);
    assert!(
        signature.message.contains("Closing, and reopening {...}"),
        "{}",
        signature.message
    );
    let other = one(
        "warn-blade1-20261001.log",
        &MEMCACHED.replace(
            "/10.0.0.1:49201, #Rops=152, #Wops=7, #iq=0, topRop=null",
            "/10.0.0.2:51002, #Rops=3, #Wops=90, #iq=4, topRop=x",
        ),
    );
    assert_eq!(signature.id, other.id);
}

const TRUNCATED: &str = "[2026-10-01 12:00:00.000 GMT] WARN SystemJobThread|8 com.demandware.ImportCustomObject Sites-demo-Site STOREFRONT mpsWkpQgnP RnB1_2a3b-0-00 1 - String value truncated for {\"productID\":\"ABC123\",\"name\":\"Long synthetic name\"}\n";

#[test]
fn a_truncated_json_payload_collapses_to_one_signature() {
    let signature = one("warn-blade1-20261001.log", TRUNCATED);
    assert!(
        signature
            .message
            .contains("String value truncated for {...}"),
        "{}",
        signature.message
    );
    let other = one(
        "warn-blade1-20261001.log",
        &TRUNCATED.replace(
            "\"productID\":\"ABC123\",\"name\":\"Long synthetic name\"",
            "\"productID\":\"XYZ999\",\"name\":\"Other\"",
        ),
    );
    assert_eq!(signature.id, other.id);
}

const COOKIE: &str = "[2026-10-01 12:00:00.000 GMT] WARN PipelineCallServlet|1|Sites-demo-Site|Default-Start|PipelineCall|abc org.apache.http.client.protocol.ResponseProcessCookies Sites-demo-Site STOREFRONT mpsWkpQgnP RnB1_2a3b-0-00 1 - Invalid cookie header \"product_view=grid; path=/\"\n";

#[test]
fn an_invalid_cookie_header_value_is_not_the_failure() {
    let signature = one("warn-blade1-20261001.log", COOKIE);
    assert!(
        signature
            .message
            .contains("Invalid cookie header \"<value>\""),
        "{}",
        signature.message
    );
    let other = one(
        "warn-blade1-20261001.log",
        &COOKIE.replace("product_view=grid; path=/", "sidebar=open; path=/account"),
    );
    assert_eq!(signature.id, other.id);
}
