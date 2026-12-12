//! An order placed through checkout, paid in Stripe Checkout and confirmed by the signed webhook,
//! with the session's lines, amounts, currency and references checked as Stripe received them.

use laravel::testing::prelude::*;
use rusty_register::models::sales::Order;
use rusty_register_stripe::models::{SessionStatus, StripeEvent};
use serde_json::json;

use crate::mock::{CHECKOUT, STRIPE, WEBHOOK_SECRET};
use crate::support::{
    Shopper, cart_rule, deliver, deliver_event, enabled, event, evidence, local, order_with, payment_of, product,
    product_with, sell_in, session_of, sessions_of, settled, tax_category, unpaid,
};

#[laravel::test(app = enabled)]
async fn an_order_is_paid_in_checkout_and_confirmed_by_the_webhook(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "123.45").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    assert_eq!(order.status.as_deref(), Some(Order::STATUS_PENDING_PAYMENT));
    assert_eq!(payment.amount, 12_345, "dollars are charged in cents");
    assert_eq!(payment.currency, "USD");
    assert_eq!(payment.mode, "test");
    assert!(payment.reference.starts_with(&format!("{}-", order.id)));
    assert!(
        sessions_of(&payment).await?.is_empty(),
        "placing the order asks Stripe nothing"
    );

    let redirect = shopper.get(&page).await;
    redirect.assert_status(303);
    assert!(redirect.header("location").unwrap_or_default().starts_with(CHECKOUT));
    let session_id = session_of(&redirect);

    let rows = sessions_of(&payment).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state(), SessionStatus::Open);
    assert_eq!(rows[0].session_id.as_deref(), Some(session_id.as_str()));

    let session = STRIPE.session(&session_id);
    assert_eq!(session["amount_total"], 12_345);
    assert_eq!(session["currency"], "usd");
    assert_eq!(session["client_reference_id"], payment.reference.as_str());
    assert_eq!(session["metadata"]["order_id"], order.id.to_string());
    assert_eq!(session["metadata"]["reference"], payment.reference.as_str());
    assert_eq!(session["customer_email"], "shopper@example.test");
    assert_eq!(session["payment_method_types"], json!(["card"]));
    assert_eq!(session["line_items"][0]["price_data"]["unit_amount"], "12345");
    assert_eq!(session["line_items"][0]["quantity"], "1");
    assert!(session["success_url"].as_str().unwrap().contains(&format!(
        "/stripe/success?reference={}&session_id={{CHECKOUT_SESSION_ID}}",
        payment.reference
    )));

    // A completed event before Stripe holds the money pays nothing.
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "payment_not_confirmed");
    unpaid(&order, &payment).await?;

    let intent = STRIPE.pay(&session_id);
    let paid = event("checkout.session.completed", STRIPE.session(&session_id));
    deliver_event(&app, paid.clone(), WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await?;

    // Stripe delivers the same event again, and another event for the same session.
    deliver_event(&app, paid.clone(), WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "duplicate");
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await?;

    let kept = StripeEvent::query()
        .filter(StripeEvent::event_id.eq(paid["id"].as_str().unwrap()))
        .first()
        .await?
        .expect("the event is kept");
    assert_eq!(kept.outcome, "order_paid");
    assert_eq!(kept.order_id, Some(i32::try_from(order.id).unwrap()));

    // The return and the payment page now lead to the confirmation.
    let back = shopper
        .get(&format!(
            "/stripe/success?reference={}&session_id={session_id}",
            payment.reference
        ))
        .await;
    back.assert_redirect_contains("/checkout/onepage/success");
    shopper
        .get(&page)
        .await
        .assert_redirect_contains("/checkout/onepage/success");

    let order = Order::find_or_fail(order.id).await?;
    let comments = rusty_register::models::sales::OrderComment::query()
        .filter(rusty_register::models::sales::OrderComment::order_id.eq(order.id))
        .get()
        .await?;
    assert_eq!(comments.len(), 1, "one comment for the payment");
    evidence("webhook", &order, &payment).await
}

#[laravel::test(app = enabled)]
async fn a_discount_shipping_and_tax_reach_stripe_as_the_order_has_them(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let category = tax_category(23).await?;
    cart_rule(15).await?;
    let product = product_with(&app, "100.00", json!({ "tax_category_id": category })).await?;

    let shopper = Shopper::new(&app);
    let (listed, _) = shopper.prepare_with(&product, "flatrate_flatrate", false).await?;
    assert!(listed.contains(&"stripe".to_owned()), "{listed:?}");
    shopper.choose("stripe", None).await.assert_ok();
    let page = local(&shopper.place_order(None).await?);
    let (order, payment) = payment_of(&page).await?;

    let cents = |value: Option<laravel::numeric::Decimal>| {
        (value
            .expect("the order has the amount")
            .to_string()
            .parse::<f64>()
            .unwrap()
            * 100.0)
            .round() as i64
    };
    let shipping = cents(order.shipping_amount.clone());
    let tax = cents(order.tax_amount.clone());
    let discount = cents(order.discount_amount.clone());
    let total = cents(order.grand_total.clone());
    assert!(shipping > 0 && tax > 0 && discount > 0, "{shipping} {tax} {discount}");
    assert_eq!(payment.amount, total);

    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let session = STRIPE.session(&session_id);
    let lines = session["line_items"].as_array().unwrap().clone();
    let line = |index: usize| {
        (
            lines[index]["price_data"]["product_data"]["name"]
                .as_str()
                .unwrap()
                .to_owned(),
            lines[index]["price_data"]["unit_amount"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                * lines[index]["quantity"].as_str().unwrap().parse::<i64>().unwrap(),
        )
    };

    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(line(0), ("Stripe test product".to_owned(), 10_000));
    assert_eq!(line(1).1, shipping);
    assert_eq!(line(2).1, tax);
    let coupon = STRIPE.coupon(session["discounts"][0]["coupon"].as_str().unwrap());
    assert_eq!(coupon["amount_off"], discount);
    assert_eq!(coupon["duration"], "once");
    assert_eq!(session["amount_total"], total, "Stripe charges the order's grand total");
    assert_eq!(10_000 + shipping + tax - discount, total);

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
    evidence("discount-shipping-tax", &order, &payment).await
}

#[laravel::test(app = enabled)]
async fn a_zero_decimal_currency_is_charged_in_whole_units(app: Application) -> laravel::Result<()> {
    sell_in("JPY").await?;
    let product = product(&app, "1500").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    assert_eq!(payment.amount, 1_500, "yen have no minor unit");
    assert_eq!(payment.currency, "JPY");
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    assert_eq!(STRIPE.session(&session_id)["amount_total"], 1_500);
    assert_eq!(STRIPE.session(&session_id)["currency"], "jpy");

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
async fn buy_now_is_paid_without_touching_the_cart(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "40.00").await?;
    let shopper = Shopper::new(&app);

    let (listed, token) = shopper.prepare_with(&product, "free_free", true).await?;
    let token = token.expect("buy now gives a token");
    assert!(listed.contains(&"stripe".to_owned()), "{listed:?}");
    shopper.choose("stripe", Some(&token)).await.assert_ok();
    let redirect = shopper.place_order(Some(&token)).await?;
    assert!(
        redirect.contains("buy_now="),
        "checkout keeps the buy now token: {redirect}"
    );

    let page = local(&redirect);
    let (order, payment) = payment_of(&page).await?;
    assert_eq!(payment.amount, 4_000);

    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&session_id);
    shopper
        .get(&format!(
            "/stripe/success?reference={}&session_id={session_id}",
            payment.reference
        ))
        .await
        .assert_redirect_contains("/checkout/onepage/success");
    settled(&order, &payment, &intent).await?;
    evidence("buy-now", &order, &payment).await
}
