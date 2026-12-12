//! The shopper's way back from Stripe Checkout: a return proves nothing by itself; only a session
//! of the payment in the link, read as paid from Stripe's API, pays the order.

use laravel::testing::prelude::*;
use rusty_register_stripe::models::SessionStatus;

use crate::mock::{STRIPE, WEBHOOK_SECRET};
use crate::support::{
    deliver, enabled, evidence, order_with, product, sell_in, session_of, sessions_of, settled, unpaid,
};

fn success(reference: &str, session_id: &str) -> String {
    format!("/stripe/success?reference={reference}&session_id={session_id}")
}

#[laravel::test(app = enabled)]
async fn the_return_pays_the_order_once_stripe_reads_the_session_as_paid(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));

    let intent = STRIPE.pay(&session_id);
    shopper
        .get(&success(&payment.reference, &session_id))
        .await
        .assert_redirect_contains("/checkout/onepage/success");
    settled(&order, &payment, &intent).await?;

    // The webhook arrives afterwards and pays nothing twice.
    deliver(
        &app,
        "checkout.session.completed",
        STRIPE.session(&session_id),
        WEBHOOK_SECRET,
    )
    .await
    .assert_json_path("status", "order_paid");
    settled(&order, &payment, &intent).await?;
    evidence("return", &order, &payment).await
}

#[laravel::test(app = enabled)]
async fn a_return_before_payment_pays_nothing(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));

    // Typed in by hand, without paying: back to the payment page.
    shopper
        .get(&success(&payment.reference, &session_id))
        .await
        .assert_redirect_contains(&format!("/stripe/pay/{}", payment.reference));
    unpaid(&order, &payment).await?;

    // Processing: the shopper waits; the order still is not paid.
    STRIPE.pay_later(&session_id);
    shopper
        .get(&success(&payment.reference, &session_id))
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"waiting\"");
    unpaid(&order, &payment).await
}

#[laravel::test(app = enabled)]
async fn a_return_naming_another_session_pays_nothing(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (first, first_page, order, payment) = order_with(&app, &product).await?;
    first.get(&first_page).await.assert_status(303);
    let (second, second_page, other_order, other_payment) = order_with(&app, &product).await?;
    let other_session = session_of(second.get(&second_page).await.assert_status(303));
    let other_intent = STRIPE.pay(&other_session);

    // The paid session of another order, and a session id made up.
    for session_id in [other_session.as_str(), "cs_test_made_up", ""] {
        first
            .get(&success(&payment.reference, session_id))
            .await
            .assert_redirect_contains(&format!("/stripe/pay/{}", payment.reference));
    }
    unpaid(&order, &payment).await?;
    assert!(
        rusty_register_stripe::models::StripePayment::find_or_fail(other_payment.id)
            .await?
            .state
            != "paid"
    );

    // A return for an unknown payment is a 404.
    first
        .get(&success("1-unknown", &other_session))
        .await
        .assert_status(404);

    // The other order is paid by its own return.
    second
        .get(&success(&other_payment.reference, &other_session))
        .await
        .assert_redirect_contains("/checkout/onepage/success");
    settled(&other_order, &other_payment, &other_intent).await
}

#[laravel::test(app = enabled)]
async fn a_cancelled_payment_keeps_the_order_waiting_and_payable(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, order, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));

    shopper
        .get(&format!("/stripe/cancel?reference={}", payment.reference))
        .await
        .assert_ok()
        .assert_see("data-stripe-status=\"cancelled\"")
        .assert_see(&format!("/stripe/pay/{}", payment.reference));
    unpaid(&order, &payment).await?;

    // Paying again goes to the same session.
    assert_eq!(session_of(shopper.get(&page).await.assert_status(303)), session_id);
    assert_eq!(sessions_of(&payment).await?.len(), 1);
    assert_eq!(sessions_of(&payment).await?[0].state(), SessionStatus::Open);

    // A cancel link without a payment is the built-in method's: back to the cart.
    shopper
        .get("/stripe/cancel")
        .await
        .assert_redirect_contains("/checkout/cart");
    Ok(())
}
