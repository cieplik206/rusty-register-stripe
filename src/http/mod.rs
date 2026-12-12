//! The shopper's payment pages, the return from Stripe Checkout, the webhook and the pages kept
//! from the storefront's built-in Stripe method, under `/stripe`.

pub mod cashier;
pub mod pay;
pub mod redirect;
pub mod returns;
pub mod webhook;

use laravel::prelude::*;
use serde_json::{Value, json};

use crate::lang;
use crate::models::StripePayment;
use crate::money::Currency;

/// The payment a link names, or a 404.
async fn payment_of(reference: &str) -> laravel::Result<StripePayment> {
    crate::payments::payment_of(reference).await?.or_abort(404)
}

/// The storefront's order confirmation, which shows the order flashed to it.
fn to_success(session: &Session, payment: &StripePayment) -> laravel::Result<Response> {
    session.flash("order_id", payment.order_id);
    session.flash("success", lang::get("app.response.payment-success"));

    Ok(rusty_register::support::routes::redirect("shop.checkout.onepage.success")?.into_response())
}

/// The storefront's cart, with an error flashed to it.
fn to_cart(session: &Session, key: &str) -> laravel::Result<Response> {
    session.flash("error", lang::get(key));

    Ok(rusty_register::support::routes::redirect("shop.checkout.cart.index")?.into_response())
}

/// What a status page says about the payment.
struct Status<'a> {
    kind: &'static str,
    title: &'a str,
    text: &'a str,
    /// Where the page refreshes to by itself, if it does.
    refresh: Option<String>,
    /// The button that pays (again).
    pay: bool,
}

/// The plugin's status page for the payment.
async fn status_page(payment: &StripePayment, status: Status<'_>) -> laravel::Result<Response> {
    let order = rusty_register::models::sales::Order::find(crate::payments::order_id(payment)?).await?;
    let number = order.map(|order| order.increment_id).unwrap_or_default();
    let replace = [("order", number.as_str())];

    Ok(view(
        "stripe::status",
        json!({
            "lang": lang::all(),
            "kind": status.kind,
            "title": lang::get_with(status.title, &replace),
            "text": lang::get_with(status.text, &replace),
            "heading": lang::get_with("app.pay.title", &replace),
            "amount": amount_text(payment),
            "refresh": status.refresh,
            "pay_url": if status.pay { Value::String(route!(pay::show, payment.reference.as_str())?) } else { Value::Null },
            "shop_url": rusty_register::support::routes::url("shop.home.index", vec![])?,
        }),
    )
    .into_response())
}

fn amount_text(payment: &StripePayment) -> String {
    match Currency::of(&payment.currency) {
        Some(currency) => currency.format(payment.amount),
        None => format!("{} {}", payment.amount, payment.currency),
    }
}
