//! `POST /stripe/webhook`: Stripe's events, outside CSRF protection. Only an event signed with the
//! endpoint's secret within the tolerance is read; it must be of the shop's mode and own account; an
//! event already handled is answered without being handled again. The event's own copy of a
//! session or a charge is never trusted: both are read again from Stripe's API.
//!
//! An event Stripe should send again (Stripe or the database was unreachable) is answered with a
//! 500; everything else, handled or deliberately ignored, with a 200.

use laravel::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{Stripe, verify_signature};
use crate::config::Settings;
use crate::legacy;
use crate::models::{SessionStatus, StripeEvent};
use crate::payments::{Confirmed, Verified, confirm_session, session_closed};
use crate::refunds;

#[derive(Deserialize)]
struct Event {
    id: String,
    r#type: String,
    #[serde(default)]
    livemode: bool,
    account: Option<String>,
    data: EventData,
}

#[derive(Deserialize)]
struct EventData {
    object: Value,
}

/// `stripe.webhook`.
pub async fn store(request: Request) -> laravel::Result<Response> {
    let payload = request.content().map(|body| body.to_vec()).unwrap_or_default();
    let settings = Settings::load().await?;
    let signature = request.header("stripe-signature").unwrap_or_default();
    let now = laravel::now().timestamp().as_second();

    let signed = settings
        .webhook_secret
        .as_deref()
        .is_some_and(|secret| verify_signature(&payload, signature, secret, now, settings.webhook_tolerance));

    if !signed {
        tracing::warn!("stripe: a webhook without a valid signature was refused");
        return Ok(answer(StatusCode::BAD_REQUEST, "invalid_signature"));
    }

    let Ok(event) = serde_json::from_slice::<Event>(&payload) else {
        return Ok(answer(StatusCode::BAD_REQUEST, "invalid_payload"));
    };

    if let Some(key) = &settings.secret_key
        && event.livemode != key.mode.is_live()
    {
        return Ok(answer(StatusCode::OK, "ignored_mode"));
    }

    // The plugin charges with the shop's own account: an event of a connected account (Stripe
    // Connect) is never about one of its payments.
    if event.account.is_some() {
        tracing::warn!(event = %event.id, "stripe: an event of a connected account was ignored");
        return Ok(answer(StatusCode::OK, "ignored_account"));
    }

    if StripeEvent::query()
        .filter(StripeEvent::event_id.eq(event.id.as_str()))
        .exists()
        .await?
    {
        return Ok(answer(StatusCode::OK, "duplicate"));
    }

    match handle(&event).await {
        Ok((outcome, order_id)) => {
            remember(&event, outcome, order_id).await?;
            tracing::info!(event = %event.id, r#type = %event.r#type, outcome, order_id, "stripe: webhook");
            Ok(answer(StatusCode::OK, outcome))
        }
        Err(error) => {
            tracing::error!(event = %event.id, r#type = %event.r#type, %error, "stripe: webhook not handled");
            laravel::report(error);
            Ok(answer(StatusCode::INTERNAL_SERVER_ERROR, "error"))
        }
    }
}

async fn handle(event: &Event) -> laravel::Result<(&'static str, Option<u32>)> {
    let object = &event.data.object;
    let session_id = object["id"].as_str().unwrap_or_default();

    match event.r#type.as_str() {
        "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
            let order = order_of_session(session_id).await?;

            match confirm_session(session_id).await? {
                Confirmed::Verified(Verified::Paid) => Ok(("order_paid", order)),
                Confirmed::Verified(Verified::Processing | Verified::Open(_)) => Ok(("payment_not_confirmed", order)),
                Confirmed::Verified(Verified::Expired) => Ok(("session_expired", order)),
                Confirmed::Verified(Verified::Mismatch(_)) => Ok(("verification_failed", order)),
                Confirmed::WrongMode => Ok(("ignored_mode", order)),
                Confirmed::Unknown => legacy_session(session_id, object).await,
            }
        }
        "checkout.session.async_payment_failed" => Ok(closed(session_closed(session_id, SessionStatus::Failed).await?)),
        "checkout.session.expired" => Ok(closed(session_closed(session_id, SessionStatus::Expired).await?)),
        "charge.refunded" => refunds::charge_refunded(object).await,
        "charge.dispute.created" | "charge.dispute.closed" => refunds::dispute(&event.r#type, object).await,
        _ => Ok(("ignored", None)),
    }
}

/// A session of the storefront's built-in method, read from Stripe and its order placed.
async fn legacy_session(session_id: &str, object: &Value) -> laravel::Result<(&'static str, Option<u32>)> {
    if object["metadata"].get("cart_id").is_none() || object["metadata"].get("reference").is_some() {
        return Ok(("ignored_unknown", None));
    }

    let client = Stripe::new(&Settings::load().await?)?;
    let session = match client.retrieve_session(session_id).await {
        Ok(session) => session,
        Err(error) if error.is_not_found() => return Ok(("ignored_unknown", None)),
        Err(error) => return Err(error.into()),
    };

    if session.payment_status.as_deref() != Some("paid") {
        return Ok(("payment_not_confirmed", None));
    }

    Ok(match legacy::place_order(&client, &session).await? {
        Some(order) => ("order_placed", Some(order.id)),
        None => ("order_not_placed", None),
    })
}

fn closed(order_id: Option<i32>) -> (&'static str, Option<u32>) {
    match order_id {
        Some(order_id) => ("session_closed", u32::try_from(order_id).ok()),
        None => ("ignored_unknown", None),
    }
}

async fn order_of_session(session_id: &str) -> laravel::Result<Option<u32>> {
    Ok(crate::models::StripeCheckoutSession::query()
        .filter(crate::models::StripeCheckoutSession::session_id.eq(session_id))
        .first()
        .await?
        .and_then(|row| u32::try_from(row.order_id).ok()))
}

/// The handled event, kept against a redelivery. A concurrent delivery of the same event may have
/// kept it first; handling is idempotent, so that one stands (`ON CONFLICT DO NOTHING`, which
/// leaves a surrounding transaction usable).
async fn remember(event: &Event, outcome: &str, order_id: Option<u32>) -> laravel::Result<()> {
    let now = laravel::now();

    laravel::db::table("stripe_events")
        .insert_or_ignore([laravel::db::values! {
            event_id: event.id.chars().take(255).collect::<String>(),
            "type": event.r#type.chars().take(64).collect::<String>(),
            livemode: event.livemode,
            order_id: order_id.and_then(|id| i32::try_from(id).ok()),
            outcome: outcome.to_owned(),
            created_at: now.clone(),
            updated_at: now,
        }])
        .await?;

    Ok(())
}

fn answer(status: StatusCode, outcome: &str) -> Response {
    (status, Json(json!({ "status": outcome }))).into_response()
}
