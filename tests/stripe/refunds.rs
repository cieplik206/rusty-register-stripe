//! Refunds and disputes made in the Stripe dashboard, recorded on the order once each, from the
//! charge as Stripe's API reports it.

use laravel::testing::prelude::*;
use rusty_register::models::sales::{Order, OrderComment, Refund};
use serde_json::json;

use crate::mock::{STRIPE, WEBHOOK_SECRET};
use crate::support::{deliver, enabled, order_with, product, sell_in, session_of, settled};

fn amount(value: Option<laravel::numeric::Decimal>) -> f64 {
    value.and_then(|value| value.to_f64()).unwrap_or_default()
}

async fn paid_order(app: &Application) -> laravel::Result<(Order, String)> {
    sell_in("USD").await?;
    let product = product(app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&session_id);
    deliver(
        app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await?;
    assert_eq!(STRIPE.charge_of(&intent)["amount"], 2_500);

    Ok((order, intent))
}

#[laravel::test(app = enabled)]
async fn a_partial_then_full_refund_is_recorded_once_each(app: Application) -> laravel::Result<()> {
    let (order, intent) = paid_order(&app).await?;

    let charge = STRIPE.refund(&intent, 1_000);
    deliver(&app, "charge.refunded", charge.clone(), WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "refund_recorded");
    let refunded = Order::find_or_fail(order.id).await?;
    assert!((amount(refunded.base_grand_total_refunded) - 10.0).abs() < 0.001);

    // The same refund reported again, with the event's own copy claiming more.
    let mut inflated = charge.clone();
    inflated["amount_refunded"] = json!(2_500);
    inflated["refunded"] = json!(true);
    deliver(&app, "charge.refunded", inflated, WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "refund_already_recorded");
    assert_eq!(Refund::query().filter(Refund::order_id.eq(order.id)).count().await?, 1);

    // The rest is refunded.
    let charge = STRIPE.refund(&intent, 1_500);
    deliver(&app, "charge.refunded", charge, WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "refund_recorded");
    let refunded = Order::find_or_fail(order.id).await?;
    assert!((amount(refunded.base_grand_total_refunded) - 25.0).abs() < 0.001);
    assert_eq!(Refund::query().filter(Refund::order_id.eq(order.id)).count().await?, 2);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn a_refund_of_a_charge_the_shop_did_not_take_is_ignored(app: Application) -> laravel::Result<()> {
    let (order, _) = paid_order(&app).await?;

    deliver(
        &app,
        "charge.refunded",
        json!({ "id": "ch_test_unknown" }),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "charge_not_found");

    STRIPE.insert_charge(json!({
        "id": "ch_test_foreign",
        "object": "charge",
        "payment_intent": "pi_test_foreign",
        "amount": 2_500,
        "amount_refunded": 2_500,
        "refunded": true,
        "currency": "usd",
        "livemode": false,
    }));
    deliver(
        &app,
        "charge.refunded",
        json!({ "id": "ch_test_foreign" }),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "order_not_found");

    assert_eq!(Refund::query().filter(Refund::order_id.eq(order.id)).count().await?, 0);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn a_dispute_is_noted_on_the_order_once(app: Application) -> laravel::Result<()> {
    let (order, intent) = paid_order(&app).await?;
    let dispute = json!({
        "id": "dp_test_1",
        "object": "dispute",
        "payment_intent": intent,
        "amount": 2_500,
        "currency": "usd",
        "reason": "product_not_received",
        "status": "needs_response",
    });

    deliver(&app, "charge.dispute.created", dispute.clone(), WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "dispute_recorded");
    deliver(&app, "charge.dispute.created", dispute.clone(), WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "dispute_already_recorded");

    let mut closed = dispute;
    closed["status"] = json!("won");
    deliver(&app, "charge.dispute.closed", closed, WEBHOOK_SECRET)
        .await
        .assert_json_path("status", "dispute_recorded");

    let comments: Vec<String> = OrderComment::query()
        .filter(OrderComment::order_id.eq(order.id))
        .get()
        .await?
        .into_iter()
        .map(|comment| comment.comment)
        .collect();
    assert_eq!(
        comments.iter().filter(|comment| comment.contains("dp_test_1")).count(),
        2,
        "{comments:?}"
    );
    Ok(())
}
