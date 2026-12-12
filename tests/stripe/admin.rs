//! The method's section of the admin panel, which the plugin now declares itself: shown with the
//! other payment methods, saved under the built-in method's codes per channel (and per locale for
//! the texts), validated as before, never showing a key, and always second to the environment.

use laravel::testing::prelude::*;
use rusty_register::models::user::Admin;
use rusty_register::support::core::{self, config};
use rusty_register::support::routes;
use serde_json::{Value, json};

use crate::counter::{self, beside_stripe};
use crate::mock::{STRIPE, TEST_KEY, WEBHOOK_SECRET};
use crate::support::{Shopper, enabled, order_with, product, save_setting, sell_in, session_of};

fn index() -> String {
    routes::url(
        "admin.configuration.index",
        vec!["sales".into(), "payment_methods".into()],
    )
    .unwrap()
}

fn store() -> String {
    routes::url(
        "admin.configuration.store",
        vec!["sales".into(), "payment_methods".into()],
    )
    .unwrap()
}

async fn admin() -> laravel::Result<Value> {
    let admin = Admin::factory().create().await?;
    Ok(json!({ rusty_register::http::auth::admin::SESSION_KEY: admin.id }))
}

fn form(locale: &str, stripe: Value) -> Value {
    json!({
        "locale": locale,
        "channel": "default",
        "sales": { "payment_methods": { "stripe": stripe } },
    })
}

async fn rows(code: &str) -> laravel::Result<Vec<(Option<String>, Option<String>, String)>> {
    let rows = rusty_register::models::core::CoreConfig::query()
        .filter(rusty_register::models::core::CoreConfig::code.eq(code))
        .get()
        .await?;
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| (row.channel_code, row.locale_code, row.value))
        .collect();
    rows.sort();
    Ok(rows)
}

/// The keys of `config('core')`'s sections, in order.
fn keys(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| item["key"].as_str().map(str::to_owned))
        .collect()
}

#[laravel::test(app = enabled)]
async fn the_section_is_added_once_and_every_section_of_the_core_stays(app: Application) -> laravel::Result<()> {
    let items = config::get("core").and_then(Value::as_array).expect("config('core')");

    // The core's own sections, as it ships them: the plugin adds its section and changes no other.
    let path = app.config().app.resource_path("data/config/core.json");
    let shipped: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let shipped_keys = keys(&shipped);
    assert!(shipped_keys.iter().any(|key| key == "sales.payment_methods"));
    assert!(
        !shipped_keys.iter().any(|key| key.starts_with("sales.payment_methods.")),
        "the core declares no method's section: {shipped_keys:?}"
    );

    let mut expected = shipped_keys.clone();
    expected.push("sales.payment_methods.stripe".to_owned());
    let mut added = keys(items);
    added.sort();
    expected.sort();
    assert_eq!(added, expected, "the section once, beside the core's sections");
    for section in &shipped {
        let kept = items
            .iter()
            .find(|item| item["key"] == section["key"])
            .expect("the core's section stays");
        assert_eq!(kept, section, "unchanged");
    }

    let field = config::field("sales.payment_methods.stripe.title").expect("the field is declared");
    assert_eq!(field["channel_based"], true);
    assert_eq!(field["locale_based"], true);
    assert!(
        config::field("sales.payment_methods.stripe.api_key").is_none(),
        "no key in the form"
    );
    Ok(())
}

#[laravel::test(app = beside_stripe)]
async fn the_section_sits_beside_another_packages_section(_app: Application) -> laravel::Result<()> {
    let items = config::get("core").and_then(Value::as_array).expect("config('core')");
    let keys = keys(items);

    for key in ["sales.payment_methods", "sales.payment_methods.stripe", counter::KEY] {
        assert_eq!(keys.iter().filter(|existing| *existing == key).count(), 1, "{key} once");
    }
    assert!(config::field("sales.payment_methods.stripe.title").is_some());
    assert!(config::field(&format!("{}.title", counter::KEY)).is_some());
    Ok(())
}

#[laravel::test(app = beside_stripe)]
async fn the_admin_sees_the_section_and_never_a_saved_key(app: Application) -> laravel::Result<()> {
    save_setting("sandbox", "1").await?;
    save_setting("api_test_key", "sk_test_saved_in_the_panel_000000").await?;
    save_setting("webhook_test_secret", "whsec_saved_in_the_panel_000000").await?;

    let page = app.get(index()).with_session(admin().await?).await;
    page.assert_ok();
    let html = page.text();

    assert!(html.contains("sales.payment_methods.stripe"), "the section is listed");
    assert!(html.contains(counter::KEY), "beside the other package's method");
    assert!(
        !html.contains("sk_test_saved_in_the_panel"),
        "a saved key is never sent to the browser"
    );
    assert!(!html.contains("whsec_saved_in_the_panel"));
    assert!(
        !html.contains(TEST_KEY) && !html.contains(WEBHOOK_SECRET),
        "nor a key of the environment"
    );
    Ok(())
}

#[laravel::test(app = enabled)]
async fn saving_keeps_the_codes_channels_and_locales(app: Application) -> laravel::Result<()> {
    let session = admin().await?;
    save_setting("api_test_key", "sk_test_saved_in_the_panel_000000").await?;

    app.post(store())
        .with_session(session.clone())
        .json(form(
            "en",
            json!({ "active": "1", "title": "Card payment", "description": "Visa, Mastercard", "sandbox": "1", "sort": "3" }),
        ))
        .await
        .assert_redirect();
    app.post(store())
        .with_session(session)
        .json(form(
            "de",
            json!({ "active": "1", "title": "Kartenzahlung", "description": "Visa", "sandbox": "1", "sort": "3" }),
        ))
        .await
        .assert_redirect();

    let default = Some("default".to_owned());
    assert_eq!(
        rows("sales.payment_methods.stripe.title").await?,
        vec![
            (default.clone(), Some("de".to_owned()), "Kartenzahlung".to_owned()),
            (default.clone(), Some("en".to_owned()), "Card payment".to_owned()),
        ]
    );
    assert_eq!(
        rows("sales.payment_methods.stripe.sort").await?,
        vec![(default.clone(), None, "3".to_owned())]
    );
    assert_eq!(
        rows("sales.payment_methods.stripe.active").await?,
        vec![(default.clone(), None, "1".to_owned())]
    );
    assert_eq!(
        rows("sales.payment_methods.stripe.api_test_key").await?.len(),
        1,
        "the saved key is kept, untouched"
    );

    let core = core::load().await?;
    assert_eq!(
        config::display(&core.config_data_in("sales.payment_methods.stripe.title", Some("default"), Some("de"))),
        "Kartenzahlung"
    );

    // Checkout lists the method as saved.
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let shopper = Shopper::new(&app);
    shopper.prepare(&product).await?;
    let methods = shopper
        .post_json(
            &routes::url("shop.checkout.onepage.shipping_methods.store", vec![])?,
            json!({ "shipping_method": "free_free" }),
        )
        .await;
    let stripe = methods.json()["payment_methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|method| method["method"] == "stripe")
        .cloned()
        .expect("Stripe is offered");
    assert_eq!(stripe["method_title"], "Card payment");
    assert_eq!(stripe["description"], "Visa, Mastercard");
    assert_eq!(stripe["sort"], 3);
    Ok(())
}

#[laravel::test(app = beside_stripe)]
async fn the_section_is_validated_as_before(app: Application) -> laravel::Result<()> {
    let session = admin().await?;

    // The title's rule behaves exactly as for the core's former own methods, whose section the
    // counter of the tests keeps (the core resolves `required_if:active,1` against the request's
    // root, as Bagisto does).
    let blank_title = |method: &str| {
        json!({
            "locale": "en",
            "channel": "default",
            "sales": { "payment_methods": { method: { "active": "1", "title": "", "sort": "1" } } },
        })
    };
    let core_method = app
        .post(store())
        .with_session(session.clone())
        .json(blank_title(counter::CODE))
        .await
        .status();
    let stripe = app
        .post(store())
        .with_session(session.clone())
        .json(blank_title("stripe"))
        .await
        .status();
    assert_eq!(stripe, core_method);
    app.post(store())
        .with_session(session.clone())
        .json(form("en", json!({ "active": "1", "title": "Stripe", "sort": "0" })))
        .await
        .assert_unprocessable()
        .assert_invalid(&["sales.payment_methods.stripe.sort"]);
    app.post(store())
        .with_session(session.clone())
        .json(form("en", json!({ "active": "1", "title": "Stripe", "sort": "two" })))
        .await
        .assert_unprocessable()
        .assert_invalid(&["sales.payment_methods.stripe.sort"]);
    app.post(store())
        .with_session(session.clone())
        .json(form("en", json!({ "active": "maybe", "title": "Stripe", "sort": "1" })))
        .await
        .assert_unprocessable()
        .assert_invalid(&["sales.payment_methods.stripe.active"]);
    assert!(
        rows("sales.payment_methods.stripe.title")
            .await?
            .iter()
            .all(|row| row.2.is_empty()),
        "the invalid requests saved nothing"
    );
    assert!(
        rows("sales.payment_methods.stripe.sort")
            .await?
            .iter()
            .all(|row| row.2 == "1")
    );

    // Switched off (with another registered method left on, as the core requires), the rest of the
    // section is neither required nor saved.
    app.post(store())
        .with_session(session)
        .json(json!({
            "locale": "en",
            "channel": "default",
            "sales": { "payment_methods": {
                counter::CODE: { "active": "1", "title": "Test counter", "sort": "2" },
                "stripe": { "active": "0", "title": "", "sort": "" },
            } },
        }))
        .await
        .assert_redirect()
        .assert_session_missing("error");
    assert_eq!(
        rows("sales.payment_methods.stripe.active").await?,
        vec![(Some("default".to_owned()), None, "0".to_owned())]
    );
    assert!(
        rows("sales.payment_methods.stripe.sort")
            .await?
            .iter()
            .all(|row| row.2 == "1"),
        "a field that depends on `active:1` is not saved while it is off"
    );
    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_only_payment_method_is_not_switched_off(app: Application) -> laravel::Result<()> {
    let session = admin().await?;
    save_setting("active", "1").await?;

    // The core keeps one registered method on; a method no package registers here does not count.
    for others in [
        json!({}),
        json!({ "cashondelivery": { "active": "1", "title": "Cash On Delivery", "sort": "2" } }),
    ] {
        let mut methods = others;
        methods["stripe"] = json!({ "active": "0", "title": "", "sort": "" });
        app.post(store())
            .with_session(session.clone())
            .json(json!({ "locale": "en", "channel": "default", "sales": { "payment_methods": methods } }))
            .await
            .assert_redirect()
            .assert_session_present("error");

        let core = core::load().await?;
        assert!(
            config::is_truthy(&core.config_data("sales.payment_methods.stripe.active")),
            "Stripe stays on"
        );
    }
    assert!(
        rows("sales.payment_methods.cashondelivery.active").await?.is_empty(),
        "nothing is saved for a method no package registers"
    );
    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_environment_wins_over_keys_saved_in_the_panel(app: Application) -> laravel::Result<()> {
    // A key saved in the panel that Stripe would refuse: the environment's key is used instead.
    save_setting("sandbox", "1").await?;
    save_setting("api_test_key", "sk_test_saved_in_the_panel_000000").await?;
    save_setting("webhook_test_secret", "whsec_saved_in_the_panel_000000").await?;

    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, _, _) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    STRIPE.pay(&session_id);

    crate::support::deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    Ok(())
}
