//! Checkout Sessions the storefront's built-in Stripe method opened before the plugin replaced it:
//! a shopper who paid one still gets the order of their cart, once, from the return or the webhook,
//! and its refunds are still recorded.

use laravel::testing::prelude::*;
use rusty_register::models::checkout::Cart as CartModel;
use rusty_register::models::sales::{Order, OrderTransaction, Refund};
use serde_json::{Value, json};

use crate::mock::{STRIPE, WEBHOOK_SECRET};
use crate::support::{Shopper, deliver, enabled, product, sell_in};

/// A cart ready to pay with Stripe, and the session the built-in method opened for it, paid.
async fn legacy_session(
    shopper: &Shopper<'_>,
    app: &Application,
    noted_total: Option<&str>,
) -> laravel::Result<(CartModel, Value)> {
    sell_in("USD").await?;
    let product = product(app, "25.00").await?;
    shopper.prepare(&product).await?;
    shopper.choose("stripe", None).await.assert_ok();

    let cart = CartModel::query()
        .latest(CartModel::id)
        .first()
        .await?
        .expect("the shopper's cart");
    let total = cart.base_grand_total.clone().expect("the cart has a total").to_string();
    // Carts of tests running side by side share ids; Stripe's ids must not.
    let unique = laravel::str::uuid().simple().to_string();
    let id = format!("cs_test_legacy_{unique}");
    let intent = format!("pi_test_legacy_{unique}");

    let session = json!({
        "id": id,
        "object": "checkout.session",
        "status": "complete",
        "payment_status": "paid",
        "amount_total": 2_500,
        "currency": "usd",
        "client_reference_id": null,
        "metadata": { "cart_id": cart.id.to_string(), "base_grand_total": noted_total.unwrap_or(&total) },
        "livemode": false,
        "expires_at": 0,
        "payment_intent": {
            "id": intent,
            "object": "payment_intent",
            "status": "succeeded",
            "amount": 2_500,
            "amount_received": 2_500,
            "currency": "usd",
            "livemode": false,
        },
    });
    STRIPE.insert_session(session.clone());
    STRIPE.insert_charge(json!({
        "id": format!("ch_test_legacy_{unique}"),
        "object": "charge",
        "payment_intent": intent,
        "amount": 2_500,
        "amount_refunded": 0,
        "refunded": false,
        "currency": "usd",
        "livemode": false,
    }));

    Ok((cart, session))
}

async fn order_of(cart: &CartModel) -> laravel::Result<Vec<Order>> {
    Order::query().filter(Order::cart_id.eq(cart.id as i32)).get().await
}

#[laravel::test(app = enabled)]
async fn the_return_of_an_earlier_session_places_its_order_once(app: Application) -> laravel::Result<()> {
    let shopper = Shopper::new(&app);
    let (cart, session) = legacy_session(&shopper, &app, None).await?;
    let id = session["id"].as_str().unwrap();
    let intent = session["payment_intent"]["id"].as_str().unwrap();

    shopper
        .get(&format!("/stripe/success?session_id={id}"))
        .await
        .assert_redirect_contains("/checkout/onepage/success");

    let orders = order_of(&cart).await?;
    assert_eq!(orders.len(), 1);
    let order = &orders[0];
    assert_eq!(order.status.as_deref(), Some(Order::STATUS_PROCESSING));
    let transactions = OrderTransaction::query()
        .filter(OrderTransaction::order_id.eq(order.id))
        .get()
        .await?;
    assert_eq!(transactions.len(), 1);
    assert_eq!(transactions[0].transaction_id, intent);
    assert_eq!(transactions[0].payment_method.as_deref(), Some("stripe"));

    // The webhook of the same session finds the order.
    deliver(&app, "checkout.session.completed", session.clone(), WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "order_placed");
    assert_eq!(order_of(&cart).await?.len(), 1);

    // A refund of its charge is recorded on it.
    let charge = STRIPE.refund(intent, 500);
    deliver(&app, "charge.refunded", charge, WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "refund_recorded");
    assert_eq!(Refund::query().filter(Refund::order_id.eq(order.id)).count().await?, 1);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_webhook_of_an_earlier_session_places_its_order(app: Application) -> laravel::Result<()> {
    let shopper = Shopper::new(&app);
    let (cart, session) = legacy_session(&shopper, &app, None).await?;

    // The event's copy is not trusted: Stripe's API is read.
    let mut copy = session.clone();
    copy["payment_status"] = json!("unpaid");
    deliver(&app, "checkout.session.completed", copy, WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "order_placed");
    assert_eq!(order_of(&cart).await?.len(), 1);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn an_earlier_session_for_another_total_places_nothing(app: Application) -> laravel::Result<()> {
    let shopper = Shopper::new(&app);
    let (cart, session) = legacy_session(&shopper, &app, Some("19.9900")).await?;
    let id = session["id"].as_str().unwrap();

    shopper
        .get(&format!("/stripe/success?session_id={id}"))
        .await
        .assert_redirect_contains("/checkout/cart");
    deliver(&app, "checkout.session.completed", session.clone(), WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "order_not_placed");
    assert!(order_of(&cart).await?.is_empty());

    // Unpaid, or unknown to Stripe: nothing either.
    STRIPE.change(id, |session| session["payment_status"] = json!("unpaid"));
    shopper
        .get(&format!("/stripe/success?session_id={id}"))
        .await
        .assert_redirect_contains("/checkout/cart");
    shopper
        .get("/stripe/success?session_id=cs_test_nobody")
        .await
        .assert_redirect_contains("/checkout/cart");
    shopper
        .get("/stripe/success")
        .await
        .assert_redirect_contains("/checkout/cart");
    assert!(order_of(&cart).await?.is_empty());
    Ok(())
}
