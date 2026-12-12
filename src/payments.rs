//! The life of an order's Stripe payment: opened in the transaction that places the order,
//! paid through one Checkout Session or more, and settled once, whichever of the webhook, the
//! shopper's return or a later visit first finds a session Stripe reports paid.
//!
//! Nothing here trusts what a browser brings back. A session counts only once the plugin has read
//! it from Stripe's API with its own secret key and found it complete and paid, its payment intent
//! succeeded, and its mode, reference, order, amount and currency those of the payment.
//!
//! Network calls never run inside a database transaction. Every write that decides an outcome
//! runs under a lock of the payment row, taken before the lock of a session row, so concurrent
//! webhooks, returns and visits line up.

use laravel::db;
use laravel::model::{create, update};
use laravel::prelude::*;
use rusty_register::models::sales::{Invoice, Order, OrderComment, OrderTransaction};
use rusty_register::sales::invoices::{self, NewInvoice, NewInvoiceItems};
use serde_json::{Value, json};

use crate::checkout::{self, Amounts, Charge, Item, Labels};
use crate::client::{ApiError, Session, Stripe};
use crate::config::{CODE, Mode, Settings};
use crate::http::{pay, returns};
use crate::lang;
use crate::models::{SessionStatus, StripeCheckoutSession, StripePayment};
use crate::money::Currency;

/// The order's Stripe payment, opened in the transaction that places the order: its amount in
/// minor units, and the order awaiting it. Returns the shop's own page the shopper pays from,
/// the same page however often checkout asks for the same order.
pub async fn open(order: &Order) -> laravel::Result<String> {
    let existing = StripePayment::query()
        .filter(StripePayment::order_id.eq(order_key(order.id)?))
        .first()
        .await?;

    if let Some(payment) = existing {
        return route!(pay::show, payment.reference.as_str());
    }

    let settings = Settings::load().await?;
    let key = settings
        .secret_key
        .as_ref()
        .filter(|_| settings.enabled)
        .ok_or_else(|| laravel::Error::msg("Stripe is not available."))?;

    let currency = order
        .order_currency_code
        .as_deref()
        .and_then(Currency::of)
        .ok_or_else(|| laravel::Error::msg("Stripe does not charge in the order's currency."))?;

    let amount = order
        .grand_total
        .as_ref()
        .and_then(|total| currency.minor_units(total))
        .filter(|amount| currency.accepts(*amount))
        .ok_or_else(|| laravel::Error::msg("Stripe cannot charge the order's amount."))?;

    let payment = create!(StripePayment {
        order_id: order_key(order.id)?,
        reference: format!("{}-{}", order.id, laravel::str::uuid().simple()),
        amount,
        currency: currency.code.clone(),
        mode: mode_name(key.mode).to_owned(),
        state: StripePayment::AWAITING.to_owned(),
        current_session_id: None,
        paid_session_id: None,
        payment_intent: None,
        paid_at: None,
    })
    .await?;

    update!(Order::query().filter(Order::id.eq(order.id)) {
        status: Order::STATUS_PENDING_PAYMENT.to_owned(),
    })
    .await?;

    tracing::info!(
        order_id = order.id,
        payment = payment.id,
        amount,
        currency = %currency.code,
        "stripe: payment opened"
    );

    route!(pay::show, payment.reference.as_str())
}

/// Where a visit of the payment page leaves the shopper.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// On to Stripe Checkout.
    Redirect(String),
    Paid,
    /// The request to Stripe is out or its answer was lost; the page asks again shortly.
    Processing,
    /// Stripe holds a complete session whose payment is still being processed.
    Waiting,
    /// Stripe refused to open a session; the shopper may try again.
    Failed,
    /// Stripe is switched off or its keys changed mode since the payment was opened.
    Unavailable,
}

/// Sends the shopper to the open session of the payment, or opens one: the session whose answer
/// was lost is asked for again under the same idempotency key, a closed one is replaced.
pub async fn start(payment: &StripePayment) -> laravel::Result<Outcome> {
    if payment.is_paid() {
        return Ok(Outcome::Paid);
    }

    // An order the shop canceled or closed while it waited is not paid any more.
    let order = Order::find(order_id(payment)?).await?;
    if order.as_ref().is_none_or(|order| {
        matches!(
            order.status.as_deref(),
            Some(Order::STATUS_CANCELED | Order::STATUS_CLOSED | Order::STATUS_FRAUD)
        )
    }) {
        return Ok(Outcome::Unavailable);
    }

    let settings = Settings::load().await?;
    let Ok(client) = Stripe::new(&settings) else {
        return Ok(Outcome::Unavailable);
    };

    if !settings.enabled || client.key().mode.is_live() != payment.is_live() {
        return Ok(Outcome::Unavailable);
    }

    for _ in 0..2 {
        match claim(payment.id).await? {
            Claim::Paid => return Ok(Outcome::Paid),
            Claim::Reuse(session) => {
                if let Some(outcome) = reuse(&client, payment, &session).await? {
                    return Ok(outcome);
                }
            }
            Claim::Send(session) => return send(&client, &settings, payment, session).await,
        }
    }

    Ok(Outcome::Failed)
}

enum Claim {
    Paid,
    Reuse(StripeCheckoutSession),
    Send(StripeCheckoutSession),
}

/// Under the payment's lock: the current session when the shopper can still pay through it, the
/// unanswered one to send again, or a new one.
async fn claim(payment_id: i64) -> laravel::Result<Claim> {
    db::transaction(async |_| {
        let mut payment = lock_payment(payment_id).await?;

        if payment.is_paid() {
            return Ok(Claim::Paid);
        }

        let latest = current_session(&payment).await?;

        if let Some(mut session) = latest.clone() {
            match session.state() {
                SessionStatus::Open | SessionStatus::Complete => return Ok(Claim::Reuse(session)),
                SessionStatus::Sending | SessionStatus::Uncertain => {
                    update!(session {
                        status: SessionStatus::Sending.as_str().to_owned()
                    })
                    .await?;
                    return Ok(Claim::Send(session));
                }
                SessionStatus::Failed | SessionStatus::Expired => {}
            }
        }

        let session = create!(StripeCheckoutSession {
            payment_id: payment.id,
            order_id: payment.order_id,
            number: latest.map_or(1, |session| session.number + 1),
            idempotency_key: laravel::str::uuid().to_string(),
            session_id: None,
            coupon_id: None,
            status: SessionStatus::Sending.as_str().to_owned(),
            payment_status: None,
            url: None,
            expires_at: None,
        })
        .await?;

        update!(payment {
            current_session_id: Some(session.id)
        })
        .await?;

        Ok(Claim::Send(session))
    })
    .await
}

/// Where an open or complete session leaves the shopper, read afresh from Stripe; `None` when it
/// expired and a new one is needed.
async fn reuse(
    client: &Stripe,
    payment: &StripePayment,
    session: &StripeCheckoutSession,
) -> laravel::Result<Option<Outcome>> {
    let expiring = session
        .expires_at
        .is_some_and(|expires_at| expires_at <= laravel::now().timestamp().as_second() + 60);

    if session.state() == SessionStatus::Open && expiring {
        close(session.id, SessionStatus::Expired).await?;
        return Ok(None);
    }

    Ok(match verify(client, payment, session).await {
        Ok(Verified::Paid) => Some(Outcome::Paid),
        Ok(Verified::Open(url)) => Some(Outcome::Redirect(url)),
        Ok(Verified::Processing) => Some(Outcome::Waiting),
        Ok(Verified::Expired) => None,
        Ok(Verified::Mismatch(_)) => Some(Outcome::Failed),
        Err(error) => {
            tracing::warn!(session = session.id, %error, "stripe: session unavailable");
            Some(match &session.url {
                Some(url) if session.state() == SessionStatus::Open => Outcome::Redirect(url.clone()),
                _ => Outcome::Processing,
            })
        }
    })
}

/// Asks Stripe for the session (and its coupon) and records the answer.
async fn send(
    client: &Stripe,
    settings: &Settings,
    payment: &StripePayment,
    mut session: StripeCheckoutSession,
) -> laravel::Result<Outcome> {
    let order = Order::find_or_fail(order_id(payment)?).await?;
    let Some(currency) = Currency::of(&payment.currency) else {
        return record_answer(payment.id, session.id, Err(refused("unsupported currency")), settings).await;
    };

    let charge = match charge_of(&order, &currency).await {
        Ok(charge) if charge.total == payment.amount => charge,
        Ok(charge) => {
            tracing::error!(
                order_id = order.id,
                payment = payment.amount,
                order_total = charge.total,
                "stripe: the order's total no longer matches the payment"
            );
            return record_answer(payment.id, session.id, Err(refused("amount changed")), settings).await;
        }
        Err(error) => {
            tracing::error!(order_id = order.id, %error, "stripe: the order cannot be charged");
            return record_answer(payment.id, session.id, Err(refused("not chargeable")), settings).await;
        }
    };

    if charge.discount > 0 && session.coupon_id.is_none() {
        let coupon = client
            .create_coupon(
                &json!({
                    "name": lang::get("app.line-items.discount"),
                    "amount_off": charge.discount,
                    "currency": currency.lower(),
                    "duration": "once",
                    "max_redemptions": 1,
                    "metadata": { "reference": payment.reference, "order_id": payment.order_id },
                }),
                &format!("{}-coupon", session.idempotency_key),
            )
            .await;

        match coupon.map(|coupon| coupon["id"].as_str().map(str::to_owned)) {
            Ok(Some(id)) => {
                update!(session { coupon_id: Some(id) }).await?;
            }
            Ok(None) => {
                return record_answer(payment.id, session.id, Err(uncertain("coupon without id")), settings).await;
            }
            Err(error) => return record_answer(payment.id, session.id, Err(error), settings).await,
        }
    }

    let parameters = session_parameters(
        settings,
        payment,
        &order,
        &currency,
        &charge,
        session.coupon_id.as_deref(),
    )?;

    tracing::info!(
        order_id = order.id,
        session = session.id,
        number = session.number,
        amount = payment.amount,
        "stripe: opening a checkout session"
    );

    let answer = client.create_session(&parameters, &session.idempotency_key).await;

    record_answer(payment.id, session.id, answer, settings).await
}

/// Records Stripe's answer to the session's request. An answer never overrides a session id the
/// row already holds.
async fn record_answer(
    payment_id: i64,
    row_id: i64,
    answer: Result<Session, ApiError>,
    settings: &Settings,
) -> laravel::Result<Outcome> {
    db::transaction(async |_| {
        let _payment = lock_payment(payment_id).await?;
        let mut row = lock_session(row_id).await?;

        match answer {
            Ok(session) => {
                let url = session.url.clone().filter(|url| leads_to_checkout(settings, url));

                if url.is_none() && session.status.as_deref() == Some("open") {
                    tracing::error!(session = row.id, "stripe: the session leads off Stripe Checkout");
                }

                match row.session_id.as_deref() {
                    None => {
                        update!(row {
                            session_id: Some(session.id.clone()),
                            url: url,
                            expires_at: session.expires_at,
                            status: stripe_status(&session).as_str().to_owned(),
                            payment_status: session.payment_status.clone(),
                        })
                        .await?;
                        tracing::info!(
                            order_id = row.order_id,
                            session = row.id,
                            "stripe: checkout session opened"
                        );
                    }
                    Some(known) if known == session.id => {}
                    Some(_) => {
                        tracing::error!(
                            session = row.id,
                            "stripe: an idempotent request answered another session"
                        );
                    }
                }
            }
            Err(error) => {
                tracing::warn!(session = row.id, %error, "stripe: checkout session not opened");

                if row.session_id.is_none() && row.state().is_unanswered() {
                    let status = match error {
                        ApiError::Uncertain(_) => SessionStatus::Uncertain,
                        ApiError::Refused { .. } | ApiError::NotConfigured => SessionStatus::Failed,
                    };
                    update!(row {
                        status: status.as_str().to_owned()
                    })
                    .await?;
                }
            }
        }

        Ok(match (row.state(), &row.url) {
            (SessionStatus::Open, Some(url)) => Outcome::Redirect(url.clone()),
            (SessionStatus::Open, None) => Outcome::Failed,
            (SessionStatus::Complete, _) => Outcome::Waiting,
            (SessionStatus::Sending | SessionStatus::Uncertain, _) => Outcome::Processing,
            (SessionStatus::Failed | SessionStatus::Expired, _) => Outcome::Failed,
        })
    })
    .await
}

/// What Stripe holds for one of the payment's sessions, read with the shop's own key.
#[derive(Debug, PartialEq, Eq)]
pub enum Verified {
    /// The order is paid by the session (now or before).
    Paid,
    /// The shopper can still pay at the URL.
    Open(String),
    /// Complete, but the payment is still being processed (a delayed payment method).
    Processing,
    Expired,
    /// The session is not what the plugin opened for the payment; it settles nothing.
    Mismatch(String),
}

/// Reads the session from Stripe, checks it is the payment's, and settles the order when Stripe
/// reports it complete and paid.
pub async fn verify(
    client: &Stripe,
    payment: &StripePayment,
    row: &StripeCheckoutSession,
) -> Result<Verified, laravel::Error> {
    let Some(session_id) = row.session_id.as_deref() else {
        return Ok(Verified::Processing);
    };

    let session = match client.retrieve_session(session_id).await {
        Ok(session) => session,
        Err(error) if error.is_not_found() => return Ok(Verified::Mismatch("unknown to Stripe".into())),
        Err(error) => return Err(error.into()),
    };

    if let Err(reason) = matches_payment(&session, &Expected::of(payment), client.key().mode) {
        tracing::error!(
            order_id = payment.order_id,
            session = row.id,
            reason,
            "stripe: a checkout session does not match its payment"
        );
        comment(
            payment,
            &lang::get_with("app.comment.mismatch", &[("session", session_id), ("reason", reason)]),
        )
        .await?;
        return Ok(Verified::Mismatch(reason.to_owned()));
    }

    let status = stripe_status(&session);
    let paid = status == SessionStatus::Complete && session.payment_status.as_deref() == Some("paid");

    if paid {
        match intent_succeeded(&session, &Expected::of(payment)) {
            Ok(()) => {}
            Err(reason @ NOT_SUCCEEDED) => {
                tracing::warn!(
                    order_id = payment.order_id,
                    session = row.id,
                    reason,
                    "stripe: the session's payment is not confirmed"
                );
                note_status(row.id, status, session.payment_status.as_deref()).await?;
                return Ok(Verified::Processing);
            }
            Err(reason) => {
                // The payment intent succeeded for something other than this payment.
                tracing::error!(
                    order_id = payment.order_id,
                    session = row.id,
                    reason,
                    "stripe: a payment intent does not match its payment"
                );
                comment(
                    payment,
                    &lang::get_with("app.comment.mismatch", &[("session", session_id), ("reason", reason)]),
                )
                .await?;
                note_status(row.id, status, session.payment_status.as_deref()).await?;
                return Ok(Verified::Mismatch(reason.to_owned()));
            }
        }

        let intent = session.payment_intent_id().unwrap_or_default().to_owned();
        settle(payment.id, row.id, &intent).await?;

        return Ok(Verified::Paid);
    }

    note_status(row.id, status, session.payment_status.as_deref()).await?;

    Ok(match status {
        SessionStatus::Open => match row.url.clone() {
            Some(url) => Verified::Open(url),
            None => Verified::Mismatch("no checkout URL".into()),
        },
        SessionStatus::Expired => Verified::Expired,
        _ => Verified::Processing,
    })
}

/// What a session must show to pay the payment.
pub struct Expected<'a> {
    pub reference: &'a str,
    pub order_id: i32,
    pub amount: i64,
    pub currency: &'a str,
    pub live: bool,
}

impl<'a> Expected<'a> {
    pub fn of(payment: &'a StripePayment) -> Self {
        Self {
            reference: &payment.reference,
            order_id: payment.order_id,
            amount: payment.amount,
            currency: &payment.currency,
            live: payment.is_live(),
        }
    }
}

/// The checks that make a session the payment's: its mode, reference, order, amount and currency.
pub fn matches_payment(session: &Session, payment: &Expected<'_>, mode: Mode) -> Result<(), &'static str> {
    if session.livemode != payment.live || mode.is_live() != payment.live {
        return Err("mode");
    }

    if session.client_reference_id.as_deref() != Some(payment.reference)
        || session.metadata_text("reference").as_deref() != Some(payment.reference)
    {
        return Err("reference");
    }

    if session.metadata_text("order_id") != Some(payment.order_id.to_string()) {
        return Err("order");
    }

    if !session
        .currency
        .as_deref()
        .is_some_and(|currency| currency.eq_ignore_ascii_case(payment.currency))
    {
        return Err("currency");
    }

    if session.amount_total != Some(payment.amount) {
        return Err("amount");
    }

    Ok(())
}

/// The payment intent has not (yet) succeeded: the payment is still being processed.
const NOT_SUCCEEDED: &str = "payment intent not succeeded";

/// The session's payment intent, expanded, succeeded for the payment's amount and currency.
fn intent_succeeded(session: &Session, payment: &Expected<'_>) -> Result<(), &'static str> {
    let intent = &session.payment_intent;

    if intent["status"].as_str() != Some("succeeded") {
        return Err(NOT_SUCCEEDED);
    }

    if intent["amount_received"].as_i64() != Some(payment.amount) || intent["amount"].as_i64() != Some(payment.amount) {
        return Err("payment intent amount");
    }

    if !intent["currency"]
        .as_str()
        .is_some_and(|currency| currency.eq_ignore_ascii_case(payment.currency))
    {
        return Err("payment intent currency");
    }

    if intent["livemode"].as_bool() != Some(payment.live) {
        return Err("payment intent mode");
    }

    Ok(())
}

/// What a webhook's session event did.
#[derive(Debug, PartialEq, Eq)]
pub enum Confirmed {
    Verified(Verified),
    /// No session of the plugin has the id.
    Unknown,
    /// The keys are of the other mode than the payment's.
    WrongMode,
}

/// A session a webhook names, read from Stripe and settled when paid. Fails when Stripe cannot be
/// read, so the webhook asks Stripe to deliver the event again.
pub async fn confirm_session(session_id: &str) -> laravel::Result<Confirmed> {
    let Some(row) = StripeCheckoutSession::query()
        .filter(StripeCheckoutSession::session_id.eq(session_id))
        .first()
        .await?
    else {
        return Ok(Confirmed::Unknown);
    };

    let payment = StripePayment::find_or_fail(row.payment_id).await?;
    let client = Stripe::new(&Settings::load().await?)?;

    if client.key().mode.is_live() != payment.is_live() {
        return Ok(Confirmed::WrongMode);
    }

    Ok(Confirmed::Verified(verify(&client, &payment, &row).await?))
}

/// A webhook's word that a session's delayed payment failed, or that it expired: the session is
/// closed so the next visit opens a new one. The order keeps waiting for its payment.
pub async fn session_closed(session_id: &str, status: SessionStatus) -> laravel::Result<Option<i32>> {
    let Some(row) = StripeCheckoutSession::query()
        .filter(StripeCheckoutSession::session_id.eq(session_id))
        .first()
        .await?
    else {
        return Ok(None);
    };

    if close(row.id, status).await? && status == SessionStatus::Failed {
        let payment = StripePayment::find_or_fail(row.payment_id).await?;
        comment(
            &payment,
            &lang::get_with("app.comment.payment-failed", &[("session", session_id)]),
        )
        .await?;
    }

    Ok(Some(row.order_id))
}

/// Closes a session that is not complete; whether it changed.
async fn close(row_id: i64, status: SessionStatus) -> laravel::Result<bool> {
    let Some(row) = StripeCheckoutSession::find(row_id).await? else {
        return Ok(false);
    };

    db::transaction(async |_| {
        let _payment = lock_payment(row.payment_id).await?;
        let mut row = lock_session(row_id).await?;

        if matches!(row.state(), SessionStatus::Complete) || row.state().is_closed() {
            return Ok(false);
        }

        update!(row {
            status: status.as_str().to_owned()
        })
        .await?;

        Ok(true)
    })
    .await
}

/// Keeps the status Stripe last gave a session that is not paid.
async fn note_status(row_id: i64, status: SessionStatus, payment_status: Option<&str>) -> laravel::Result<()> {
    let Some(row) = StripeCheckoutSession::find(row_id).await? else {
        return Ok(());
    };

    db::transaction(async |_| {
        let _payment = lock_payment(row.payment_id).await?;
        let mut row = lock_session(row_id).await?;

        if row.state() == SessionStatus::Complete || row.status == status.as_str() {
            return Ok(());
        }

        update!(row {
            status: status.as_str().to_owned(),
            payment_status: payment_status.map(str::to_owned),
        })
        .await?;

        Ok(())
    })
    .await
}

/// Marks the order paid by the session, once: the invoice of what is left to invoice, the
/// transaction of the payment intent, and the order on to processing. A second paid session of a
/// paid order, and a payment of a canceled order, are left for a refund in Stripe.
async fn settle(payment_id: i64, row_id: i64, intent: &str) -> laravel::Result<()> {
    db::transaction(async |_| {
        let mut payment = lock_payment(payment_id).await?;
        let mut row = lock_session(row_id).await?;

        if row.state() != SessionStatus::Complete || row.payment_status.as_deref() != Some("paid") {
            update!(row {
                status: SessionStatus::Complete.as_str().to_owned(),
                payment_status: Some("paid".to_owned()),
            })
            .await?;
        }

        let order = Order::query()
            .filter(Order::id.eq(order_id(&payment)?))
            .lock_for_update()
            .first()
            .await?
            .ok_or_else(|| laravel::Error::msg("The order of the payment is gone."))?;

        if payment.is_paid() {
            if payment.paid_session_id != Some(row.id) {
                tracing::error!(
                    order_id = order.id,
                    session = row.id,
                    paid_session = payment.paid_session_id,
                    "stripe: a second payment of a paid order is confirmed"
                );
                add_comment(
                    &order,
                    &lang::get_with("app.comment.second-payment", &[("payment", intent)]),
                )
                .await?;
            }

            return Ok(());
        }

        update!(payment {
            state: StripePayment::PAID.to_owned(),
            paid_session_id: Some(row.id),
            payment_intent: Some(intent.to_owned()),
            paid_at: Some(laravel::now()),
        })
        .await?;

        if order.status.as_deref() == Some(Order::STATUS_CANCELED) {
            tracing::error!(
                order_id = order.id,
                session = row.id,
                "stripe: a canceled order was paid"
            );
            add_comment(
                &order,
                &lang::get_with("app.comment.canceled-paid", &[("payment", intent)]),
            )
            .await?;
            return Ok(());
        }

        let invoice = if order.can_invoice().await? {
            Some(invoice(&order).await?)
        } else {
            Invoice::query()
                .filter(Invoice::order_id.eq(order.id))
                .order_by(Invoice::id.desc())
                .first()
                .await?
        };

        create!(OrderTransaction {
            transaction_id: intent.to_owned(),
            status: Some("paid".to_owned()),
            r#type: Some(CODE.to_owned()),
            amount: order.base_grand_total.clone(),
            payment_method: Some(CODE.to_owned()),
            data: Some(json!({
                "stripe_session_id": row.session_id,
                "stripe_payment_intent_id": intent,
                "stripe_payment_status": "paid",
                "amount": payment.amount,
                "currency": payment.currency,
                "mode": payment.mode,
                "session": row.number,
            })),
            invoice_id: invoice.map_or(0, |invoice| invoice.id),
            order_id: order.id,
        })
        .await?;

        let order = Order::find_or_fail(order.id).await?;

        if matches!(
            order.status.as_deref(),
            Some(Order::STATUS_PENDING | Order::STATUS_PENDING_PAYMENT)
        ) {
            update!(Order::query().filter(Order::id.eq(order.id)) {
                status: Order::STATUS_PROCESSING.to_owned(),
            })
            .await?;
        }

        add_comment(&order, &lang::get_with("app.comment.paid", &[("payment", intent)])).await?;

        tracing::info!(
            order_id = order.id,
            session = row.id,
            payment_intent = intent,
            amount = payment.amount,
            currency = %payment.currency,
            "stripe: order paid"
        );

        Ok(())
    })
    .await
}

/// The order's lines, shipping, tax and discount in its own currency.
pub async fn charge_of(order: &Order, currency: &Currency) -> Result<Charge, laravel::Error> {
    let items = order
        .items()
        .get()
        .await?
        .into_iter()
        .map(|item| Item {
            name: item.name.clone().or(item.sku.clone()).unwrap_or_default(),
            quantity: i64::from(item.qty_ordered.unwrap_or(0)),
            total: item.total,
        })
        .collect();

    let zero = || "0".parse().expect("zero parses");
    let amounts = Amounts {
        items,
        shipping: order.shipping_amount.clone().unwrap_or_else(zero),
        tax: order.tax_amount.clone().unwrap_or_else(zero),
        discount: order.discount_amount.clone().unwrap_or_else(zero),
        grand_total: order.grand_total.clone().unwrap_or_else(zero),
    };

    let shipping = order
        .shipping_title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| lang::get("app.line-items.shipping"));

    Ok(checkout::charge(
        currency,
        &amounts,
        &Labels {
            shipping,
            tax: lang::get("app.line-items.tax"),
            rounding: lang::get("app.line-items.rounding"),
            order: lang::get_with("app.payment.description", &[("order", &order.increment_id)]),
        },
    )?)
}

/// The Checkout Session's parameters. They depend only on the order and the payment, so a resend
/// under the same idempotency key asks for exactly the same session.
fn session_parameters(
    settings: &Settings,
    payment: &StripePayment,
    order: &Order,
    currency: &Currency,
    charge: &Charge,
    coupon: Option<&str>,
) -> laravel::Result<Value> {
    let reference = payment.reference.as_str();
    let description = lang::get_with("app.payment.description", &[("order", &order.increment_id)]);
    let metadata = json!({
        "reference": reference,
        "order_id": payment.order_id,
        "order_increment_id": order.increment_id,
    });

    let mut parameters = json!({
        "mode": "payment",
        "client_reference_id": reference,
        "line_items": charge.lines.iter().map(|line| json!({
            "price_data": {
                "currency": currency.lower(),
                "unit_amount": line.unit_amount,
                "product_data": { "name": line.name },
            },
            "quantity": line.quantity,
        })).collect::<Vec<_>>(),
        "success_url": format!(
            "{}?reference={reference}&session_id={{CHECKOUT_SESSION_ID}}",
            route!(returns::success)?
        ),
        "cancel_url": format!("{}?reference={reference}", route!(returns::cancel)?),
        "metadata": metadata,
        "payment_intent_data": { "description": description, "metadata": metadata },
        "locale": "auto",
    });

    if let Some(email) = order.customer_email.as_deref().filter(|email| email.contains('@')) {
        parameters["customer_email"] = json!(email);
    }

    if let Some(coupon) = coupon {
        parameters["discounts"] = json!([{ "coupon": coupon }]);
    }

    if !settings.payment_method_types.is_empty() {
        parameters["payment_method_types"] = json!(settings.payment_method_types);
    }

    Ok(parameters)
}

/// Stripe's checkout pages, or the test double's when the API is one.
fn leads_to_checkout(settings: &Settings, url: &str) -> bool {
    if settings.api_base == "https://api.stripe.com" {
        url.starts_with("https://checkout.stripe.com/")
    } else {
        url.starts_with("https://") || url.starts_with("http://")
    }
}

fn stripe_status(session: &Session) -> SessionStatus {
    match session.status.as_deref() {
        Some("complete") => SessionStatus::Complete,
        Some("expired") => SessionStatus::Expired,
        _ => SessionStatus::Open,
    }
}

fn refused(reason: &str) -> ApiError {
    ApiError::Refused {
        status: 0,
        kind: "plugin".into(),
        message: reason.into(),
    }
}

fn uncertain(reason: &str) -> ApiError {
    ApiError::Uncertain(reason.into())
}

pub fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Test => "test",
        Mode::Live => "live",
    }
}

/// The payment's current session.
pub async fn current_session(payment: &StripePayment) -> laravel::Result<Option<StripeCheckoutSession>> {
    match payment.current_session_id {
        Some(id) => StripeCheckoutSession::find(id).await,
        None => Ok(None),
    }
}

/// The payment a link names.
pub async fn payment_of(reference: &str) -> laravel::Result<Option<StripePayment>> {
    StripePayment::query()
        .filter(StripePayment::reference.eq(reference))
        .first()
        .await
}

/// Every item's quantity still to invoice, invoiced.
pub async fn invoice(order: &Order) -> laravel::Result<Invoice> {
    let items = order.items().get().await?;

    invoices::create(
        NewInvoice {
            order_id: order.id,
            invoice: NewInvoiceItems {
                items: items.iter().map(|item| (item.id, item.qty_to_invoice())).collect(),
            },
        },
        None,
        None,
    )
    .await
}

/// The comment on the order, once; false when the order has it already.
pub async fn add_comment(order: &Order, comment: &str) -> laravel::Result<bool> {
    let exists = OrderComment::query()
        .filter(OrderComment::order_id.eq(order.id))
        .filter(OrderComment::comment.eq(comment))
        .exists()
        .await?;

    if exists {
        return Ok(false);
    }

    create!(OrderComment {
        order_id: Some(order.id),
        comment: comment.to_owned(),
        customer_notified: false,
    })
    .await?;

    Ok(true)
}

async fn comment(payment: &StripePayment, text: &str) -> laravel::Result<()> {
    if let Some(order) = Order::find(order_id(payment)?).await? {
        add_comment(&order, text).await?;
    }

    Ok(())
}

async fn lock_payment(id: i64) -> laravel::Result<StripePayment> {
    StripePayment::query()
        .filter(StripePayment::id.eq(id))
        .lock_for_update()
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("The Stripe payment is gone."))
}

async fn lock_session(id: i64) -> laravel::Result<StripeCheckoutSession> {
    StripeCheckoutSession::query()
        .filter(StripeCheckoutSession::id.eq(id))
        .lock_for_update()
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("The Stripe checkout session is gone."))
}

fn order_key(id: u32) -> laravel::Result<i32> {
    i32::try_from(id).map_err(|_| laravel::Error::msg("The order id is out of range."))
}

pub fn order_id(payment: &StripePayment) -> laravel::Result<u32> {
    u32::try_from(payment.order_id).map_err(|_| laravel::Error::msg("The order id is out of range."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payment() -> Expected<'static> {
        Expected {
            reference: "7-abc",
            order_id: 7,
            amount: 1999,
            currency: "EUR",
            live: false,
        }
    }

    fn session(overrides: Value) -> Session {
        let mut value = json!({
            "id": "cs_test_1",
            "status": "complete",
            "payment_status": "paid",
            "amount_total": 1999,
            "currency": "eur",
            "client_reference_id": "7-abc",
            "metadata": { "reference": "7-abc", "order_id": "7" },
            "livemode": false,
            "payment_intent": {
                "id": "pi_1", "status": "succeeded", "amount": 1999, "amount_received": 1999,
                "currency": "eur", "livemode": false,
            },
        });
        if let (Value::Object(base), Value::Object(overrides)) = (&mut value, overrides) {
            base.extend(overrides);
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn accepts_only_the_payments_own_session() {
        let payment = payment();

        assert_eq!(matches_payment(&session(json!({})), &payment, Mode::Test), Ok(()));
        assert_eq!(intent_succeeded(&session(json!({})), &payment), Ok(()));
        assert_eq!(matches_payment(&session(json!({})), &payment, Mode::Live), Err("mode"));
        assert_eq!(
            matches_payment(&session(json!({ "livemode": true })), &payment, Mode::Test),
            Err("mode")
        );
        assert_eq!(
            matches_payment(
                &session(json!({ "client_reference_id": "8-abc" })),
                &payment,
                Mode::Test
            ),
            Err("reference")
        );
        assert_eq!(
            matches_payment(
                &session(json!({ "metadata": { "reference": "7-abc", "order_id": "8" } })),
                &payment,
                Mode::Test
            ),
            Err("order")
        );
        assert_eq!(
            matches_payment(&session(json!({ "amount_total": 1998 })), &payment, Mode::Test),
            Err("amount")
        );
        assert_eq!(
            matches_payment(&session(json!({ "currency": "usd" })), &payment, Mode::Test),
            Err("currency")
        );
        assert!(intent_succeeded(&session(json!({ "payment_intent": "pi_1" })), &payment).is_err());
        assert!(
            intent_succeeded(
                &session(json!({ "payment_intent": { "id": "pi_1", "status": "processing" } })),
                &payment
            )
            .is_err()
        );
    }
}
