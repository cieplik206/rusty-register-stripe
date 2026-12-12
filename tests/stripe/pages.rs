//! The routes kept from the storefront's built-in method and the plugin's own pages: the Cashier
//! payment page, `/stripe/redirect`, an unknown payment, a payment of a key in another mode, and
//! the only route outside CSRF protection.

use laravel::testing::prelude::*;
use serde_json::json;

use crate::mock::{LIVE_KEY, STRIPE};
use crate::support::{enabled, order_with, product, sell_in, session_of, stripe_envs};

#[laravel::test(app = enabled)]
async fn the_cashier_page_of_a_plugin_payment_leads_to_its_payment_page(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, _, payment) = order_with(&app, &product).await?;
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    let intent = STRIPE.pay(&session_id);
    shopper
        .get(&format!(
            "/stripe/success?reference={}&session_id={session_id}",
            payment.reference
        ))
        .await
        .assert_redirect_contains("/checkout/onepage/success");

    app.get(format!("/stripe/payment/{intent}"))
        .await
        .assert_status(303)
        .assert_redirect_contains(&format!("/stripe/pay/{}", payment.reference));
    app.get("/stripe/payment/pi_test_unknown").await.assert_status(404);
    app.get("/stripe/payment/pi_test_unknown?redirect=https://evil.example/")
        .await
        .assert_status(403);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn the_old_redirect_route_leads_to_checkout(app: Application) -> laravel::Result<()> {
    app.get("/stripe/redirect")
        .await
        .assert_redirect_contains("/checkout/onepage");
    Ok(())
}

#[laravel::test(app = enabled)]
async fn an_unknown_payment_page_is_a_404(app: Application) -> laravel::Result<()> {
    app.get("/stripe/pay/1-unknown").await.assert_status(404);
    app.get("/stripe/cancel?reference=1-unknown").await.assert_status(404);
    Ok(())
}

#[laravel::test(app = enabled)]
async fn only_the_webhook_is_outside_csrf_protection(app: Application) -> laravel::Result<()> {
    // Without a token the core's CSRF check refuses a POST to another plugin path; the webhook
    // answers for itself (here: no signature).
    app.post("/stripe/webhook")
        .header("content-type", "application/json")
        .body("{}")
        .await
        .assert_status(400)
        .assert_json_path("status", "invalid_signature");
    let status = app.post("/stripe/success").json(json!({})).await.status();
    assert_ne!(status, 200, "the return is not a POST route");
    Ok(())
}

fn live() -> Application {
    rusty_register::testing::configure()
        .with_providers(|providers| {
            providers.add(rusty_register_stripe::StripeServiceProvider);
        })
        .with_envs(stripe_envs(&[("STRIPE_SECRET_KEY", LIVE_KEY)]))
        .create()
}

#[laravel::test(app = live)]
async fn a_live_key_opens_live_sessions(app: Application) -> laravel::Result<()> {
    sell_in("USD").await?;
    let product = product(&app, "25.00").await?;
    let (shopper, page, _, payment) = order_with(&app, &product).await?;
    assert_eq!(payment.mode, "live");
    let session_id = session_of(shopper.get(&page).await.assert_status(303));
    assert!(session_id.starts_with("cs_live_"), "{session_id}");
    assert_eq!(STRIPE.session(&session_id)["livemode"], true);
    Ok(())
}
