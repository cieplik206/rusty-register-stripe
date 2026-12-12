//! Stripe's webhook: only a signed, fresh event of the shop's mode and account is read; the
//! session or charge it names is read again from Stripe's API and checked against the payment
//! (status, mode, reference, order, amount and currency) before anything is booked.

use laravel::testing::prelude::*;
use rusty_register_stripe::client::sign;
use rusty_register_stripe::models::{SessionStatus, StripeEvent};
use serde_json::{Value, json};

use crate::mock::{STRIPE, WEBHOOK_SECRET};
use crate::support::{
    deliver, deliver_event, enabled, event, order_with, product, sell_in, session_of, sessions_of, settled,
    stripe_envs, unpaid,
};

async fn post(app: &Application, payload: &str, signature: Option<&str>) -> laravel::testing::TestResponse {
    let mut request = app.post("/stripe/webhook").header("content-type", "application/json");
    if let Some(signature) = signature {
        request = request.header("stripe-signature", signature);
    }
    request.body(payload.to_owned()).await
}

async fn events() -> laravel::Result<u64> {
    StripeEvent::query().count().await
}

#[laravel::test(app = enabled)]
async fn an_event_without_a_valid_signature_is_refused(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    STRIPE.pay(&session_id);

    let payload = event("checkout.session.completed", STRIPE.session(&session_id)).to_string();
    let now = laravel::now().timestamp().as_second();
    let before = events().await?;

    let refused = [
        None,
        Some(String::new()),
        Some("t=1,v1=00".to_owned()),
        Some(sign(payload.as_bytes(), "whsec_some_other_endpoint", now)),
        Some(sign(payload.as_bytes(), WEBHOOK_SECRET, now - 400)),
        Some(sign(payload.as_bytes(), WEBHOOK_SECRET, now + 400)),
        Some(sign(format!("{payload} ").as_bytes(), WEBHOOK_SECRET, now)),
    ];

    for signature in refused {
        post(&app, &payload, signature.as_deref())
            .await
            .assert_status(400)
            .assert_json_path("status", "invalid_signature");
    }

    // Signed, but not an event.
    post(&app, "[1, 2]", Some(&sign(b"[1, 2]", WEBHOOK_SECRET, now)))
        .await
        .assert_status(400)
        .assert_json_path("status", "invalid_payload");

    assert_eq!(events().await?, before, "nothing refused is kept");
    unpaid(&order, &payment).await?;

    // The same payload, signed now, pays the order.
    post(&app, &payload, Some(&sign(payload.as_bytes(), WEBHOOK_SECRET, now)))
        .await
        .assert_ok()
        .assert_json_path("status", "order_paid");
    Ok(())
}

fn without_secret() -> Application {
    let envs = stripe_envs(&[("STRIPE_WEBHOOK_SECRET", "")]);
    rusty_register::testing::configure()
        .with_providers(|providers| {
            providers.add(rusty_register_stripe::StripeServiceProvider);
        })
        .with_envs(envs)
        .create()
}

#[laravel::test(app = without_secret)]
async fn without_a_webhook_secret_every_event_is_refused(app: Application) -> laravel::Result<()> {
    let payload = json!({ "id": "evt_x", "type": "ping", "livemode": false, "data": { "object": {} } }).to_string();
    let now = laravel::now().timestamp().as_second();

    post(&app, &payload, Some(&sign(payload.as_bytes(), "", now)))
        .await
        .assert_status(400)
        .assert_json_path("status", "invalid_signature");
    Ok(())
}

#[laravel::test(app = enabled)]
async fn events_of_another_mode_or_account_are_ignored(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    STRIPE.pay(&session_id);

    let mut live = event("checkout.session.completed", STRIPE.session(&session_id));
    live["livemode"] = json!(true);
    deliver_event(&app, live, WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "ignored_mode");

    let mut connected = event("checkout.session.completed", STRIPE.session(&session_id));
    connected["account"] = json!("acct_someone_else");
    deliver_event(&app, connected, WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "ignored_account");

    deliver(&app, "customer.created", json!({ "id": "cus_1" }), WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "ignored");

    unpaid(&order, &payment).await
}

#[laravel::test(app = enabled)]
async fn the_event_copy_is_never_trusted(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));

    // The event claims the session is paid; Stripe's API says it is not.
    let mut forged = STRIPE.session(&session_id);
    forged["payment_status"] = json!("paid");
    forged["status"] = json!("complete");
    deliver(&app, "checkout.session.completed", forged, WEBHOOK_SECRET)
        .await
        .assert_ok()
        .assert_json_path("status", "payment_not_confirmed");

    // A session Stripe does not know.
    deliver(
        &app,
        "checkout.session.completed",
        json!({ "id": "cs_test_unknown", "metadata": { "reference": payment.reference } }),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "ignored_unknown");

    unpaid(&order, &payment).await
}

/// Stripe reports the paid session with `change` applied: the payment is not booked.
async fn mismatch(app: &Application, change: impl FnOnce(&mut Value)) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    STRIPE.pay(&session_id);
    STRIPE.change(&session_id, change);

    deliver(
        app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok()
    .assert_json_path("status", "verification_failed");
    shopper
        .get(&format!(
            "/stripe/success?reference={}&session_id={session_id}",
            payment.reference
        ))
        .await
        .assert_redirect_contains("/stripe/pay/");

    unpaid(&order, &payment).await?;
    let comments = rusty_register::models::sales::OrderComment::query()
        .filter(rusty_register::models::sales::OrderComment::order_id.eq(order.id))
        .count()
        .await?;
    assert!(comments >= 1, "the admin is told why the payment was not booked");
    Ok(())
}

#[laravel::test(app = enabled)]
async fn a_session_charging_another_amount_is_not_booked(app: Application) -> laravel::Result<()> {
    mismatch(&app, |session| {
        session["amount_total"] = json!(100);
        session["payment_intent"]["amount"] = json!(100);
        session["payment_intent"]["amount_received"] = json!(100);
    })
    .await
}

#[laravel::test(app = enabled)]
async fn a_session_charging_another_currency_is_not_booked(app: Application) -> laravel::Result<()> {
    mismatch(&app, |session| {
        session["currency"] = json!("eur");
        session["payment_intent"]["currency"] = json!("eur");
    })
    .await
}

#[laravel::test(app = enabled)]
async fn a_session_of_another_order_is_not_booked(app: Application) -> laravel::Result<()> {
    mismatch(&app, |session| {
        session["metadata"]["order_id"] = json!("999999");
    })
    .await
}

#[laravel::test(app = enabled)]
async fn a_session_whose_intent_did_not_receive_the_money_is_not_booked(app: Application) -> laravel::Result<()> {
    mismatch(&app, |session| {
        session["payment_intent"]["amount_received"] = json!(1);
    })
    .await
}

#[laravel::test(app = enabled)]
async fn a_delayed_payment_is_booked_when_it_succeeds(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));

    STRIPE.pay_later(&session_id);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "payment_not_confirmed");
    shopper
        .get(&page)
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"waiting\"");
    unpaid(&order, &payment).await?;

    STRIPE.succeed(&session_id);
    let intent = STRIPE.session(&session_id)["payment_intent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    deliver(
        &app,
        "checkout.session.async_payment_succeeded",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await
}

#[laravel::test(app = enabled)]
async fn a_failed_or_expired_session_is_replaced_by_a_new_one(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let first = session_of(shopper.get(&page).await.assert_status(303));

    // The delayed payment fails.
    STRIPE.pay_later(&first);
    STRIPE.change(&first, |session| {
        session["payment_intent"]["status"] = json!("requires_payment_method")
    });
    deliver(
        &app,
        "checkout.session.async_payment_failed",
        STRIPE.session(&first),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "session_closed");
    assert_eq!(sessions_of(&payment).await?[0].state(), SessionStatus::Failed);

    let second = session_of(shopper.get(&page).await.assert_status(303));
    assert_ne!(second, first);

    // The second session expires unpaid.
    STRIPE.expire(&second);
    deliver(
        &app,
        "checkout.session.expired",
        STRIPE.session(&second),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "session_closed");

    let third = session_of(shopper.get(&page).await.assert_status(303));
    assert_ne!(third, second);
    let rows = sessions_of(&payment).await?;
    assert_eq!(
        rows.iter().map(|row| (row.number, row.state())).collect::<Vec<_>>(),
        vec![
            (1, SessionStatus::Failed),
            (2, SessionStatus::Expired),
            (3, SessionStatus::Open)
        ]
    );
    assert_eq!(
        rows.iter()
            .map(|row| row.idempotency_key.clone())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3,
        "each session has its own idempotency key"
    );
    unpaid(&order, &payment).await?;

    let intent = STRIPE.pay(&third);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&third),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await
}

#[laravel::test(app = enabled)]
async fn a_second_paid_session_is_noted_not_booked_again(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let first = session_of(shopper.get(&page).await.assert_status(303));

    // The first session expired at Stripe while the shopper still had its page open and paid it.
    STRIPE.expire(&first);
    let second = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&second);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&second),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");

    STRIPE.change(&first, |session| session["status"] = json!("open"));
    STRIPE.pay(&first);
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&first),
        WEBHOOK_SECRET,
    )
    .await
    .assert_ok();

    settled(&order, &payment, &intent).await?;
    let comments = rusty_register::models::sales::OrderComment::query()
        .filter(rusty_register::models::sales::OrderComment::order_id.eq(order.id))
        .get()
        .await?;
    assert!(
        comments.iter().any(|comment| comment.comment.contains(
            &STRIPE.session(&first)["payment_intent"]["id"]
                .as_str()
                .unwrap()
                .to_owned()
        )),
        "the second payment is noted for a refund: {:?}",
        comments
            .iter()
            .map(|comment| comment.comment.clone())
            .collect::<Vec<_>>()
    );
    Ok(())
}
