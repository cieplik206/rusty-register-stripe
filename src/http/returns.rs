//! `GET /stripe/success` and `GET /stripe/cancel`: where Stripe Checkout sends the shopper back.
//!
//! The return itself settles nothing: the order is paid only once the session it names, a session
//! the plugin opened for the payment in the link, reads as paid from Stripe's API. A return with a
//! session of the storefront's built-in method (no `reference`) places that session's order the
//! same way.

use laravel::prelude::*;

use super::{Status, payment_of, status_page, to_cart, to_success};
use crate::client::Stripe;
use crate::config::Settings;
use crate::legacy;
use crate::models::StripeCheckoutSession;
use crate::payments::{Verified, verify};

#[laravel::query]
pub struct Back {
    pub reference: Option<String>,
    pub session_id: Option<String>,
}

/// `stripe.payment.success`.
pub async fn success(Query(back): Query<Back>, session: Session) -> laravel::Result<Response> {
    let session_id = back.session_id.unwrap_or_default();

    let Some(reference) = back.reference.filter(|reference| !reference.is_empty()) else {
        return legacy_success(&session, &session_id).await;
    };

    let payment = payment_of(&reference).await?;

    if payment.is_paid() {
        return to_success(&session, &payment);
    }

    let row = StripeCheckoutSession::query()
        .filter(StripeCheckoutSession::payment_id.eq(payment.id))
        .filter(StripeCheckoutSession::session_id.eq(session_id.as_str()))
        .first()
        .await?;

    let waiting = Status {
        kind: "waiting",
        title: "app.pay.waiting-title",
        text: "app.pay.waiting",
        refresh: Some(format!(
            "{}?reference={}&session_id={}",
            route!(success)?,
            payment.reference,
            urlencode(&session_id)
        )),
        pay: false,
    };

    let Some(row) = row else {
        // Not a session of this payment: whatever the link says, the payment page decides.
        return Ok(Redirect::to(route!(super::pay::show, payment.reference.as_str())?).into_response());
    };

    let verified = match Stripe::new(&Settings::load().await?) {
        Ok(client) => verify(&client, &payment, &row).await,
        Err(error) => Err(error.into()),
    };

    match verified {
        Ok(Verified::Paid) => to_success(&session, &payment),
        Ok(Verified::Processing) => status_page(&payment, waiting).await,
        Ok(Verified::Open(_) | Verified::Expired | Verified::Mismatch(_)) => {
            Ok(Redirect::to(route!(super::pay::show, payment.reference.as_str())?).into_response())
        }
        Err(error) => {
            tracing::warn!(payment = payment.id, %error, "stripe: the return could not be checked");
            status_page(&payment, waiting).await
        }
    }
}

/// `stripe.payment.cancel`: the order keeps waiting for its payment, which the shopper may make
/// from here now or later.
pub async fn cancel(Query(back): Query<Back>, session: Session) -> laravel::Result<Response> {
    let Some(reference) = back.reference.filter(|reference| !reference.is_empty()) else {
        return to_cart(&session, "app.response.payment-cancelled");
    };

    let payment = payment_of(&reference).await?;

    if payment.is_paid() {
        return to_success(&session, &payment);
    }

    status_page(
        &payment,
        Status {
            kind: "cancelled",
            title: "app.pay.cancelled-title",
            text: "app.pay.cancelled",
            refresh: None,
            pay: true,
        },
    )
    .await
}

/// The return from a session of the storefront's built-in method.
async fn legacy_success(session: &Session, session_id: &str) -> laravel::Result<Response> {
    if session_id.is_empty() {
        return to_cart(session, "app.response.invalid-session");
    }

    let Ok(client) = Stripe::new(&Settings::load().await?) else {
        return to_cart(session, "app.response.provide-credentials");
    };

    let checkout = match client.retrieve_session(session_id).await {
        Ok(checkout) => checkout,
        Err(error) if error.is_not_found() => return to_cart(session, "app.response.session-invalid"),
        Err(error) => {
            tracing::warn!(%error, "stripe: an earlier session could not be read");
            return to_cart(session, "app.response.verification-failed");
        }
    };

    if legacy::cart_of(&checkout).is_none() {
        return to_cart(session, "app.response.session-invalid");
    }

    if checkout.payment_status.as_deref() != Some("paid") {
        return to_cart(session, "app.response.session-invalid");
    }

    match legacy::place_order(&client, &checkout).await? {
        Some(order) => {
            session.flash("order_id", order.id);
            session.flash("success", crate::lang::get("app.response.payment-success"));

            Ok(rusty_register::support::routes::redirect("shop.checkout.onepage.success")?.into_response())
        }
        None => to_cart(session, "app.response.cart-changed"),
    }
}

fn urlencode(text: &str) -> String {
    rusty_register::support::routes::urlencode(text)
}
