//! Retries and races: however often and however concurrently the payment page, the return and
//! the webhook arrive, Stripe holds one session per attempt (sent again under its idempotency key
//! when an answer is lost) and the order is booked once.

use laravel::testing::prelude::*;
use rusty_register_stripe::models::{SessionStatus, StripePayment};
use rusty_register_stripe::payments;

use crate::mock::{CHECKOUT, STRIPE, WEBHOOK_SECRET};
use crate::support::{
    deliver_event, enabled, event, evidence, order_with, product, sell_in, session_of, sessions_of, settled, unpaid,
};

#[laravel::test(app = enabled)]
async fn checkout_asking_again_for_the_same_order_gets_the_same_page(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (_, page, order, payment) = order_with(&app, &product).await?;

    let again = payments::open(&order).await?;
    assert!(again.ends_with(&page), "{again} {page}");
    assert_eq!(
        StripePayment::query()
            .filter(StripePayment::order_id.eq(payment.order_id))
            .count()
            .await?,
        1
    );
    Ok(())
}

#[laravel::test(app = enabled)]
async fn concurrent_visits_of_the_payment_page_open_one_session(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    let (first, second, third) = tokio::join!(shopper.get(&page), shopper.get(&page), shopper.get(&page));
    let ids: Vec<String> = [first, second, third]
        .iter()
        .map(|response| {
            response.assert_status(303);
            session_of(response)
        })
        .collect();

    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    assert_eq!(
        STRIPE.sessions_of(&payment.reference).len(),
        1,
        "Stripe holds one session"
    );
    assert_eq!(sessions_of(&payment).await?.len(), 1);
    unpaid(&order, &payment).await
}

#[laravel::test(app = enabled)]
async fn a_lost_answer_is_asked_for_again_under_the_same_key(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    STRIPE.lose_next_answer(&payment.reference);
    shopper
        .get(&page)
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"processing\"");
    let rows = sessions_of(&payment).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state(), SessionStatus::Uncertain);
    assert_eq!(rows[0].session_id, None);

    let redirect = shopper.get(&page).await;
    redirect.assert_status(303);
    assert!(redirect.header("location").unwrap().starts_with(CHECKOUT));

    let sent: Vec<_> = STRIPE
        .requests_to("POST", "/v1/checkout/sessions")
        .into_iter()
        .filter(|request| request.params["client_reference_id"] == payment.reference.as_str())
        .collect();
    assert_eq!(sent.len(), 2, "the request was sent again");
    assert_eq!(sent[0].idempotency_key, sent[1].idempotency_key);
    assert_eq!(
        sent[0].idempotency_key.as_deref(),
        Some(rows[0].idempotency_key.as_str())
    );
    assert_eq!(
        STRIPE.sessions_of(&payment.reference).len(),
        1,
        "Stripe opened one session"
    );

    let rows = sessions_of(&payment).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state(), SessionStatus::Open);
    assert_eq!(rows[0].session_id.as_deref(), Some(session_of(&redirect).as_str()));
    unpaid(&order, &payment).await
}

#[laravel::test(app = enabled)]
async fn a_server_error_is_sent_again_under_the_same_key(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, _, payment) = order_with(&app, &product).await?;

    STRIPE.refuse_next(&payment.reference, 500);
    shopper
        .get(&page)
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"processing\"");
    assert_eq!(sessions_of(&payment).await?[0].state(), SessionStatus::Uncertain);

    shopper.get(&page).await.assert_status(303);
    let keys: Vec<_> = STRIPE
        .requests_to("POST", "/v1/checkout/sessions")
        .into_iter()
        .filter(|request| request.params["client_reference_id"] == payment.reference.as_str())
        .map(|request| request.idempotency_key)
        .collect();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn a_refused_session_lets_the_shopper_try_again(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;

    STRIPE.refuse_next(&payment.reference, 400);
    shopper
        .get(&page)
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"failed\"")
        .assert_see("data-stripe-pay");
    assert_eq!(sessions_of(&payment).await?[0].state(), SessionStatus::Failed);
    unpaid(&order, &payment).await?;

    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let rows = sessions_of(&payment).await?;
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].idempotency_key, rows[1].idempotency_key);
    assert_eq!(rows[1].session_id.as_deref(), Some(session_id.as_str()));
    Ok(())
}

#[laravel::test(app = enabled)]
async fn concurrent_deliveries_and_the_return_book_the_order_once(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&session_id);

    let completed = event("checkout.session.completed", STRIPE.session(&session_id));
    let back = format!(
        "/stripe/success?reference={}&session_id={session_id}",
        payment.reference
    );
    let (first, second, other, returned) = tokio::join!(
        deliver_event(&app, completed.clone(), WEBHOOK_SECRET),
        deliver_event(&app, completed.clone(), WEBHOOK_SECRET),
        deliver_event(
            &app,
            event("checkout.session.async_payment_succeeded", STRIPE.session(&session_id)),
            WEBHOOK_SECRET
        ),
        shopper.get(&back),
    );

    for response in [&first, &second, &other] {
        response.assert_ok();
        let status = response.json()["status"].as_str().unwrap_or_default().to_owned();
        assert!(["order_paid", "duplicate"].contains(&status.as_str()), "{status}");
    }
    returned.assert_redirect_contains("/checkout/onepage/success");

    settled(&order, &payment, &intent).await?;
    evidence("concurrent", &order, &payment).await
}
