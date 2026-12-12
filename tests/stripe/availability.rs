//! When checkout offers Stripe: off until switched on, never without a usable secret key, when the
//! admin switched it off for the channel, in a currency Stripe does not take or for an amount below
//! its minimum; with the title, description and logo the admin panel or the plugin gives.

use laravel::testing::prelude::*;
use rusty_register::models::sales::{Order, OrderPayment};
use rusty_register::payment::gateways;
use rusty_register_stripe::models::StripePayment;
use serde_json::{Value, json};

use crate::counter::{self, beside_disabled_stripe, beside_stripe};
use crate::mock::{STRIPE, TEST_KEY, WEBHOOK_SECRET};
use crate::support::{
    Shopper, deliver, disabled, enabled, order_with, product, refused_without_an_order, save_setting, sell_in,
    session_of, settled, unconfigured, unpaid, with_publishable_key, with_saved_keys, without_key,
};

/// The methods checkout lists for a cart of one product at `price`, with their listings.
async fn listing<'a>(app: &'a Application, currency: &str, price: &str) -> laravel::Result<(Shopper<'a>, Vec<Value>)> {
    sell_in(currency).await?;
    let product = product(app, price).await?;
    let shopper = Shopper::new(app);
    shopper.prepare(&product).await?;

    let methods = shopper
        .post_json(
            &rusty_register::support::routes::url("shop.checkout.onepage.shipping_methods.store", vec![])?,
            json!({ "shipping_method": "free_free" }),
        )
        .await;
    methods.assert_ok();

    Ok((
        shopper,
        methods.json()["payment_methods"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    ))
}

/// Stripe is the only payment package installed: while it is not offered, checkout offers no
/// method at all, and neither Stripe nor a method no package here registers is taken, nor an order
/// placed.
async fn offers_nothing(app: &Application, currency: &str, price: &str) -> laravel::Result<()> {
    let (shopper, methods) = listing(app, currency, price).await?;

    assert!(methods.is_empty(), "the core ships no method of its own: {methods:?}");
    refused_without_an_order(&shopper, &["stripe", "cashondelivery", counter::CODE, ""]).await
}

#[laravel::test(app = unconfigured)]
async fn reports_can_name_payments_without_a_stored_title(_app: Application) -> laravel::Result<()> {
    let core = rusty_register::support::core::load().await?;
    assert_eq!(rusty_register::payment::display_title(&core, "stripe", None), "Stripe");
    assert!(!rusty_register::payment::is_offline("stripe"));
    Ok(())
}

#[laravel::test(app = unconfigured)]
async fn an_installed_plugin_is_off_by_default(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "USD", "25.00").await
}

#[laravel::test(app = disabled)]
async fn a_plugin_switched_off_offers_nothing(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "USD", "25.00").await
}

#[laravel::test(app = without_key)]
async fn a_plugin_without_a_secret_key_offers_nothing(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "USD", "25.00").await
}

#[laravel::test(app = with_publishable_key)]
async fn a_publishable_key_is_not_taken_for_the_secret_key(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "USD", "25.00").await
}

#[laravel::test(app = enabled)]
async fn the_admin_can_switch_it_off_for_the_channel(app: Application) -> laravel::Result<()> {
    save_setting("active", "0").await?;
    offers_nothing(&app, "USD", "25.00").await
}

#[laravel::test(app = enabled)]
async fn an_amount_below_stripes_minimum_is_not_offered(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "USD", "0.40").await
}

#[laravel::test(app = enabled)]
async fn a_currency_stripe_does_not_take_is_not_offered(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "XYZ", "25.00").await
}

#[laravel::test(app = enabled)]
async fn a_currency_whose_decimals_stripe_counts_differently_is_not_offered(app: Application) -> laravel::Result<()> {
    offers_nothing(&app, "ISK", "2500").await
}

#[laravel::test(app = enabled)]
async fn an_enabled_plugin_is_listed_with_its_own_title_and_logo(app: Application) -> laravel::Result<()> {
    let (_, methods) = listing(&app, "USD", "25.00").await?;
    let stripe = methods
        .iter()
        .find(|method| method["method"] == "stripe")
        .expect("Stripe is offered");

    assert_eq!(stripe["method_title"], "Stripe");
    assert_eq!(
        stripe["description"],
        "Pay securely with your credit/debit card via Stripe."
    );
    assert!(
        stripe["image"]
            .as_str()
            .unwrap_or_default()
            .contains("/vendor/stripe/images/stripe.png"),
        "{stripe}"
    );
    assert_eq!(
        gateways::all()
            .iter()
            .filter(|gateway| gateway.code() == "stripe")
            .count(),
        1
    );
    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_admin_panel_settings_of_the_built_in_method_are_kept(app: Application) -> laravel::Result<()> {
    save_setting("title", "Card payment").await?;
    save_setting("description", "Visa, Mastercard").await?;
    save_setting("sort", "7").await?;

    let (_, methods) = listing(&app, "USD", "25.00").await?;
    let stripe = methods
        .iter()
        .find(|method| method["method"] == "stripe")
        .expect("Stripe is offered");
    assert_eq!(stripe["method_title"], "Card payment");
    assert_eq!(stripe["description"], "Visa, Mastercard");
    assert_eq!(stripe["sort"].to_string().trim_matches('"'), "7");
    Ok(())
}

#[laravel::test(app = with_saved_keys)]
async fn the_keys_saved_in_the_admin_panel_still_work(app: Application) -> laravel::Result<()> {
    save_setting("sandbox", "1").await?;
    save_setting("api_test_key", TEST_KEY).await?;
    save_setting("webhook_test_secret", WEBHOOK_SECRET).await?;

    let product = {
        sell_in("USD").await?;
        product(&app, "25.00").await?
    };
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&session_id);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await
}

#[laravel::test(app = with_saved_keys)]
async fn placeholder_keys_saved_by_the_built_in_method_are_not_used(app: Application) -> laravel::Result<()> {
    save_setting("sandbox", "1").await?;
    save_setting("api_test_key", "API_TEST_KEY").await?;
    offers_nothing(&app, "USD", "25.00").await
}

#[laravel::test(app = enabled)]
async fn an_order_waiting_when_the_admin_switches_it_off_is_kept(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    save_setting("active", "0").await?;

    // The channel switch hides the method from checkout; the order already placed may still pay.
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    assert_eq!(
        Order::find_or_fail(order.id).await?.status.as_deref(),
        Some(Order::STATUS_PENDING_PAYMENT)
    );
    unpaid(&order, &payment).await?;
    let intent = STRIPE.pay(&session_id);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await
}

#[laravel::test(app = enabled)]
async fn an_order_the_shop_canceled_is_not_paid_any_more(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    laravel::model::update!(Order::query().filter(Order::id.eq(order.id)) {
        status: Order::STATUS_CANCELED.to_owned(),
    })
    .await?;

    shopper
        .get(&page)
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"unavailable\"");
    assert!(
        STRIPE.sessions_of(&payment.reference).is_empty(),
        "no session is opened"
    );
    assert!(
        rusty_register_stripe::models::StripeCheckoutSession::query()
            .filter(rusty_register_stripe::models::StripeCheckoutSession::payment_id.eq(payment.id))
            .get()
            .await?
            .is_empty()
    );
    Ok(())
}

/// The method the order was placed with.
async fn method_of(order: &Order) -> laravel::Result<String> {
    Ok(OrderPayment::query()
        .filter(OrderPayment::order_id.eq(order.id))
        .first()
        .await?
        .expect("the order's payment")
        .method)
}

/// The codes checkout lists, in its order.
fn codes(methods: &[Value]) -> Vec<&str> {
    methods.iter().filter_map(|method| method["method"].as_str()).collect()
}

#[laravel::test(app = beside_disabled_stripe)]
async fn beside_another_method_only_that_method_is_offered(app: Application) -> laravel::Result<()> {
    let (shopper, methods) = listing(&app, "USD", "25.00").await?;
    assert_eq!(codes(&methods), [counter::CODE]);
    refused_without_an_order(&shopper, &["stripe", "cashondelivery"]).await?;

    // The other method still takes the order, with nothing of Stripe's.
    shopper.choose(counter::CODE, None).await.assert_ok();
    let next = shopper.place_order(None).await?;
    assert!(next.contains("/checkout/onepage/success"), "{next}");
    let order = Order::query().first().await?.expect("the order is placed");
    assert_eq!(method_of(&order).await?, counter::CODE);
    app.assert_database_count("stripe_payments", 0).await;
    app.assert_database_count("stripe_checkout_sessions", 0).await;
    Ok(())
}

#[laravel::test(app = beside_stripe)]
async fn beside_another_method_both_are_offered_and_stripe_pays_its_own_order(app: Application) -> laravel::Result<()> {
    let (_, methods) = listing(&app, "USD", "25.00").await?;
    assert_eq!(codes(&methods), ["stripe", counter::CODE], "by their sort order");

    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&session_id);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await?;

    // A cart switched from Stripe to the other method pays with the other method.
    let other = Shopper::new(&app);
    other.prepare(&product).await?;
    other.choose("stripe", None).await.assert_ok();
    other.choose(counter::CODE, None).await.assert_ok();
    other.place_order(None).await?;
    let orders = Order::query().order_by(Order::id).get().await?;
    assert_eq!(orders.len(), 2);
    let placed = orders.last().expect("the second order");
    assert_ne!(placed.id, order.id);
    assert_eq!(method_of(placed).await?, counter::CODE);
    app.assert_database_count("stripe_payments", 1).await;
    assert_eq!(
        StripePayment::query()
            .filter(StripePayment::order_id.eq(i32::try_from(order.id).unwrap()))
            .count()
            .await?,
        1,
        "Stripe's only payment is its own order's"
    );
    Ok(())
}
