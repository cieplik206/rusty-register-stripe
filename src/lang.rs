//! The plugin's own strings, in every language the storefront's Stripe method spoke, in the
//! storefront's current locale. A string missing in a language falls back to English.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::Value;

macro_rules! catalogs {
    ($($locale:literal),* $(,)?) => {
        [$(($locale, include_str!(concat!("../resources/lang/", $locale, ".json")))),*]
    };
}

static CATALOGS: LazyLock<HashMap<&'static str, HashMap<String, String>>> = LazyLock::new(|| {
    catalogs![
        "ar", "bn", "ca", "de", "en", "es", "fa", "fr", "he", "hi_IN", "id", "it", "ja", "nl", "pl", "pt_BR", "ro",
        "ru", "sin", "sw", "tr", "uk", "zh_CN",
    ]
    .into_iter()
    .map(|(locale, json)| {
        (
            locale,
            flatten(&serde_json::from_str(json).expect("the plugin's translations parse")),
        )
    })
    .collect()
});

/// The storefront's locale, when the plugin speaks it, else English.
pub fn locale() -> String {
    let locale = rusty_register::support::translator::locale();

    if CATALOGS.contains_key(locale.as_str()) {
        locale
    } else {
        "en".to_owned()
    }
}

/// The string under `key` (`app.title`), or the key itself when English lacks it too.
pub fn get(key: &str) -> String {
    get_with(key, &[])
}

/// The string under `key` in `locale`, English filling the gap.
pub fn get_in(key: &str, locale: &str) -> String {
    CATALOGS
        .get(locale)
        .and_then(|catalog| catalog.get(key))
        .or_else(|| CATALOGS["en"].get(key))
        .cloned()
        .unwrap_or_else(|| key.to_owned())
}

/// The string under `key` with its `:placeholders` replaced.
pub fn get_with(key: &str, replace: &[(&str, &str)]) -> String {
    let line = CATALOGS
        .get(locale().as_str())
        .and_then(|catalog| catalog.get(key))
        .or_else(|| CATALOGS["en"].get(key))
        .cloned()
        .unwrap_or_else(|| key.to_owned());

    rusty_register::support::translator::make_replacements(&line, replace)
}

/// Every string of the current locale, English filling the gaps, for the views.
pub fn all() -> Value {
    let mut strings = CATALOGS["en"].clone();

    if let Some(catalog) = CATALOGS.get(locale().as_str()) {
        strings.extend(catalog.clone());
    }

    serde_json::to_value(strings).unwrap_or_default()
}

fn flatten(value: &Value) -> HashMap<String, String> {
    let mut strings = HashMap::new();
    walk(value, "", &mut strings);
    strings
}

fn walk(value: &Value, prefix: &str, strings: &mut HashMap<String, String>) {
    match value {
        Value::Object(entries) => {
            for (key, value) in entries {
                let key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                walk(value, &key, strings);
            }
        }
        Value::String(line) => {
            strings.insert(prefix.to_owned(), line.clone());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_and_polish_have_the_same_strings() {
        let mut english: Vec<_> = CATALOGS["en"].keys().collect();
        let mut polish: Vec<_> = CATALOGS["pl"].keys().collect();
        english.sort();
        polish.sort();

        assert_eq!(english, polish);
    }

    #[test]
    fn every_language_keeps_the_storefronts_strings_and_adds_none_of_its_own() {
        for (locale, catalog) in CATALOGS.iter() {
            for key in catalog.keys() {
                assert!(CATALOGS["en"].contains_key(key), "{locale} has {key}, English does not");
            }
            for key in [
                "app.title",
                "app.description",
                "app.line-items.shipping",
                "app.webhook.refund-recorded",
            ] {
                assert!(catalog.contains_key(key), "{locale} lacks {key}");
            }
        }
        assert_eq!(CATALOGS.len(), 23);
    }
}
