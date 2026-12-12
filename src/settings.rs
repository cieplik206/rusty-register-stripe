//! The method's section in the admin panel (`Configuration > Sales > Payment Methods > Stripe`),
//! added to the core's `config('core')` at boot, now that the core no longer declares it.
//!
//! The section keeps the built-in method's codes (`sales.payment_methods.stripe.*`), so the
//! settings shops saved stay where they are: per channel, the title and description also per
//! locale, with the same activation condition (`active:1`) and validation.
//!
//! The keys are not in the form. The core's configuration form sends every stored value to the
//! browser, a `password` field's included, so a key in the form would be readable by anyone who
//! opens the page. Keys come from the environment (`STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`),
//! which always wins; keys saved by the built-in method keep working while those are unset (see
//! `config::Legacy`), and `sandbox`, which chooses between them, stays in the form.

use rusty_register::support::core::config;
use rusty_register::support::translator;
use serde_json::{Value, json};

use crate::lang;

/// The section's key, the prefix of every setting's code.
pub const KEY: &str = "sales.payment_methods.stripe";

/// The core's labels, shared by every payment method's section.
const LABELS: &str = "admin::app.configuration.index.sales.payment-methods";

/// Adds the section to `config('core')` for this application: in place of a section with the
/// same key, else after the other payment methods' sections. Every other section stays as it is.
pub fn boot() {
    let mut items = match config::get("core") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };

    merge(&mut items, build("en", |_| true));
    config::set("core", Value::Array(items));
}

/// `items` with `section` in it once: replacing every section with its key (the first keeps its
/// place), else inserted after the last section under the same parent, else appended.
pub fn merge(items: &mut Vec<Value>, section: Value) {
    let key = section["key"].as_str().unwrap_or_default().to_owned();
    let mut section = Some(section);
    let mut kept = Vec::with_capacity(items.len() + 1);

    for item in items.drain(..) {
        if item["key"].as_str() == Some(key.as_str()) {
            if let Some(section) = section.take() {
                kept.push(section);
            }
            continue;
        }
        kept.push(item);
    }

    if let Some(section) = section {
        let parent = key.rsplit_once('.').map_or("", |(parent, _)| parent);
        let position = kept
            .iter()
            .rposition(|item| {
                item["key"]
                    .as_str()
                    .is_some_and(|other| other == parent || other.starts_with(&format!("{parent}.")))
            })
            .map_or(kept.len(), |index| index + 1);
        kept.insert(position, section);
    }

    *items = kept;
}

/// The section as the built-in method declared it, without its keys, labelled for the
/// application's locale.
pub fn section() -> Value {
    let locale = translator::default_locale();

    build(&locale, |key| translator::has_in(key, &locale))
}

/// The section with the core's label where `core_has` it, else the plugin's own string in `locale`
/// (the panel shows a core label in the admin's locale, a plugin string as it is).
fn build(locale: &str, core_has: impl Fn(&str) -> bool) -> Value {
    let shared = |name: &str| format!("{LABELS}.{name}");
    let own = |key: &str| lang::get_in(key, locale);
    let label = |core_key: String, own_key: &str| if core_has(&core_key) { core_key } else { own(own_key) };
    let depends = "active:1";

    json!({
        "key": KEY,
        "name": label(shared("stripe"), "admin.section"),
        "info": own("admin.section-info"),
        "sort": 1,
        "fields": [
            {
                "name": "active",
                "title": shared("status"),
                "type": "boolean",
                "default": "1",
                "channel_based": true,
                "locale_based": false,
            },
            {
                "name": "title",
                "title": shared("title"),
                "type": "text",
                "default": own("app.title"),
                "depends": depends,
                "validation": "required_if:active,1",
                "channel_based": true,
                "locale_based": true,
            },
            {
                "name": "description",
                "title": shared("description"),
                "type": "textarea",
                "default": own("app.description"),
                "depends": depends,
                "channel_based": true,
                "locale_based": true,
            },
            {
                "name": "image",
                "title": shared("logo"),
                "type": "image",
                "info": shared("logo-information"),
                "depends": depends,
                "channel_based": true,
                "locale_based": false,
                "validation": "mimes:bmp,jpeg,jpg,png,webp",
            },
            {
                "name": "sandbox",
                "title": shared("sandbox"),
                "info": own("admin.sandbox-info"),
                "type": "boolean",
                "depends": depends,
                "channel_based": true,
                "locale_based": false,
            },
            {
                "name": "sort",
                "title": shared("sort-order"),
                "type": "number",
                "default": "1",
                "depends": depends,
                "validation": "required_if:active,1|integer|min:1",
                "channel_based": true,
                "locale_based": false,
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(items: &[Value]) -> Vec<&str> {
        items.iter().map(|item| item["key"].as_str().unwrap()).collect()
    }

    #[test]
    fn adds_the_section_once_after_the_other_payment_methods() {
        let mut items = vec![
            json!({ "key": "sales.payment_methods" }),
            json!({ "key": "sales.payment_methods.cashondelivery" }),
            json!({ "key": "sales.payment_methods.paypal_standard" }),
            json!({ "key": "sales.invoice_settings" }),
        ];

        merge(&mut items, json!({ "key": KEY, "fields": [] }));
        merge(&mut items, json!({ "key": KEY, "fields": [{ "name": "active" }] }));

        assert_eq!(
            keys(&items),
            [
                "sales.payment_methods",
                "sales.payment_methods.cashondelivery",
                "sales.payment_methods.paypal_standard",
                KEY,
                "sales.invoice_settings",
            ]
        );
        assert_eq!(items[3]["fields"][0]["name"], "active", "the latest section stands");
    }

    #[test]
    fn replaces_a_section_the_core_still_declares_in_its_place() {
        let mut items = vec![
            json!({ "key": "sales.payment_methods" }),
            json!({ "key": KEY, "fields": [{ "name": "api_key", "type": "password" }] }),
            json!({ "key": "sales.payment_methods.cashondelivery", "fields": [{ "name": "active" }] }),
            json!({ "key": KEY }),
        ];
        let before = items[2].clone();

        merge(&mut items, build("en", |_| true));

        assert_eq!(
            keys(&items),
            ["sales.payment_methods", KEY, "sales.payment_methods.cashondelivery"]
        );
        assert_eq!(items[2], before, "other sections are untouched");
    }

    #[test]
    fn appends_when_there_is_no_payment_section() {
        let mut items = vec![json!({ "key": "general" })];
        merge(&mut items, json!({ "key": KEY }));
        assert_eq!(keys(&items), ["general", KEY]);
    }

    #[test]
    fn keeps_the_codes_and_never_lists_a_key() {
        let section = build("pl", |_| false);
        assert_eq!(section["name"], "Stripe");
        assert!(section["info"].as_str().unwrap().contains("STRIPE_SECRET_KEY"));
        assert_eq!(build("en", |_| true)["name"], format!("{LABELS}.stripe"));

        let fields: Vec<&str> = section["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field["name"].as_str().unwrap())
            .collect();

        assert_eq!(fields, ["active", "title", "description", "image", "sandbox", "sort"]);
        assert!(
            section["fields"]
                .as_array()
                .unwrap()
                .iter()
                .all(|field| field["type"] != "password"),
            "no secret is sent to the browser"
        );
        assert_eq!(section["fields"][1]["validation"], "required_if:active,1");
        assert_eq!(section["fields"][5]["validation"], "required_if:active,1|integer|min:1");
        assert_eq!(section["fields"][1]["locale_based"], true);
        assert!(
            section["fields"]
                .as_array()
                .unwrap()
                .iter()
                .all(|field| field["channel_based"] == true)
        );
    }
}
