//! The installed plugin in the host: off by default (and with it every payment method, as the host
//! installs no other payment package), then a simple product bought through the
//! storefront's checkout and Stripe Checkout (local double), on the host's migrated PostgreSQL
//! database.

#[path = "../../tests/stripe/mock.rs"]
#[allow(dead_code)]
mod mock;
#[path = "../../tests/stripe/support.rs"]
#[allow(dead_code)]
mod support;

use laravel::testing::prelude::*;

use mock::{STRIPE, WEBHOOK_SECRET};
use support::{Shopper, deliver, order_with, product, sell_in, session_of, settled, stripe_envs};

fn host(envs: Vec<(String, String)>) -> Application {
    let database = std::env::var("TEST_DATABASE_URL").ok();

    host::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(database.iter().map(|url| ("DATABASE_URL", url.as_str())))
        .with_envs([
            ("APP_ENV", "testing"),
            ("BCRYPT_ROUNDS", "4"),
            ("BROADCAST_CONNECTION", "discard"),
            ("CACHE_STORE", "memory"),
            ("FEATURE_STORE", "memory"),
            ("MAIL_MAILER", "log"),
            ("OTEL_SDK_DISABLED", "true"),
            ("QUEUE_CONNECTION", "sync"),
            ("SEARCH_ENGINE", "database"),
            ("SESSION_DRIVER", "memory"),
            ("SMS_SENDER", "log"),
            ("WORKFLOW_STORE", "memory"),
        ])
        .with_envs(envs)
        .refresh_database()
        .seed_once(rusty_register::seeders::bagisto)
        .create()
}

/// The host as installed: no `STRIPE_*` settings at all.
fn installed() -> Application {
    host(Vec::new())
}

/// Switched on, with a test key and a webhook secret.
fn enabled() -> Application {
    host(stripe_envs(&[]))
}

#[laravel::test(app = installed)]
async fn the_installed_plugin_stays_out_of_checkout_until_enabled(app: Application) -> laravel::Result<()> {
    app.assert_database_count("stripe_payments", 0).await;
    app.assert_database_count("stripe_checkout_sessions", 0).await;
    app.assert_database_count("stripe_events", 0).await;
    sell_in("USD").await?;
    let product = product(&app, "19.99").await?;
    let shopper = Shopper::new(&app);

    // Stripe is the host's only payment package, and the core ships no method of its own: checkout
    // offers nothing, takes neither Stripe nor a method no package here registers, and places no
    // order.
    let listed = shopper.prepare(&product).await?;
    assert!(listed.is_empty(), "{listed:?}");
    support::refused_without_an_order(&shopper, &["stripe", "cashondelivery", "moneytransfer"]).await?;
    app.assert_database_count("orders", 0).await;
    app.assert_database_count("stripe_payments", 0).await;
    println!("EVIDENCE scenario=host-disabled methods={listed:?} orders=0");

    Ok(())
}

#[laravel::test(app = enabled)]
async fn a_simple_product_is_bought_with_stripe(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "19.99").await?;

    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    assert_eq!(STRIPE.session(&session_id)["amount_total"], 1999);

    let intent = STRIPE.pay(&session_id);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "order_paid");
    shopper
        .get(&format!(
            "/stripe/success?reference={}&session_id={session_id}",
            payment.reference
        ))
        .await
        .assert_redirect_contains("/checkout/onepage/success");

    settled(&order, &payment, &intent).await?;
    support::evidence("host-purchase", &order, &payment).await?;

    Ok(())
}
