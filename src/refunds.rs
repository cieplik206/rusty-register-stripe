//! Refunds and disputes made in Stripe, recorded on the orders they touch: a refund as a refund
//! of the order (in full, or as an adjustment), a dispute as a comment, each once however often
//! Stripe reports it.
//!
//! A refund changes the order's money, so the charge is read again from Stripe's API with the
//! shop's key rather than taken from the event, and its payment intent must be one the shop was
//! paid with: an order the plugin settled, or one the storefront's built-in Stripe method placed.

use laravel::db;
use laravel::numeric::Decimal;
use rusty_register::models::sales::{Order, OrderItem, OrderTransaction};
use rusty_register::sales::refunds::{self, NewRefund, NewRefundItems};
use rusty_register::support::core::{self, config::display};
use serde_json::Value;

use crate::client::Stripe;
use crate::config::{CODE, Settings};
use crate::lang;
use crate::legacy;
use crate::models::StripePayment;
use crate::money::Currency;
use crate::payments::add_comment;

/// `charge.refunded`: what Stripe refunded beyond the order's refunds, recorded.
pub async fn charge_refunded(object: &Value) -> laravel::Result<(&'static str, Option<u32>)> {
    let client = Stripe::new(&Settings::load().await?)?;
    let Some(charge_id) = object["id"].as_str() else {
        return Ok(("ignored_invalid", None));
    };

    let charge = match client.retrieve_charge(charge_id).await {
        Ok(charge) => charge,
        Err(error) if error.is_not_found() => return Ok(("charge_not_found", None)),
        Err(error) => return Err(error.into()),
    };

    if charge["livemode"].as_bool() != Some(client.key().mode.is_live()) {
        return Ok(("ignored_mode", None));
    }

    let Some(order) = resolve_order(&client, charge["payment_intent"].as_str()).await? else {
        return Ok(("order_not_found", None));
    };

    let outcome = db::transaction(async |_| record_refund(order.id, &charge).await).await?;

    Ok((outcome, Some(order.id)))
}

async fn record_refund(order_id: u32, charge: &Value) -> laravel::Result<&'static str> {
    let order = Order::query()
        .filter(Order::id.eq(order_id))
        .lock_for_update()
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("The order of the refund is gone."))?;

    let charged = charge["amount"].as_i64().unwrap_or_default();
    let refunded = charge["amount_refunded"].as_i64().unwrap_or_default();

    if charged <= 0 || refunded <= 0 {
        return Ok("refund_already_recorded");
    }

    let base_total = number(order.base_grand_total.as_ref());
    let refunded_base = round4(base_total * refunded as f64 / charged as f64);

    let invoiced = number(order.base_grand_total_invoiced.as_ref());
    let already_refunded = number(order.base_grand_total_refunded.as_ref());
    let remaining = round4(invoiced - already_refunded);
    let amount = round4((refunded_base - already_refunded).min(remaining));

    if amount <= 0.0 {
        return Ok("refund_already_recorded");
    }

    let is_full_refund = charge["refunded"].as_bool().unwrap_or_default() || amount >= remaining;

    let refund = if is_full_refund {
        full_refund(&order, amount).await?
    } else {
        NewRefundItems {
            items: Vec::new(),
            shipping: 0.0,
            adjustment_refund: amount,
            adjustment_fee: 0.0,
        }
    };

    refunds::create(NewRefund {
        order_id: order.id,
        refund,
    })
    .await?;

    let core = core::load().await?;
    let total = match charge["currency"].as_str().and_then(Currency::of) {
        Some(currency) => currency.format(refunded),
        None => core.format_base_price(Some(refunded_base)),
    };

    add_comment(
        &order,
        &lang::get_with(
            "app.webhook.refund-recorded",
            &[("amount", &core.format_base_price(Some(amount))), ("total", &total)],
        ),
    )
    .await?;

    tracing::info!(order_id = order.id, amount, "stripe: refund recorded");

    Ok("refund_recorded")
}

/// Every item and the shipping left to refund, the difference from the amount as an adjustment.
async fn full_refund(order: &Order, amount: f64) -> laravel::Result<NewRefundItems> {
    let items: Vec<OrderItem> = order.items().get().await?;

    let mut data = NewRefundItems {
        items: items
            .iter()
            .filter(|item| item.qty_to_refund() > 0)
            .map(|item| (item.id, item.qty_to_refund()))
            .collect(),
        shipping: (number(order.base_shipping_invoiced.as_ref()) - number(order.base_shipping_refunded.as_ref()))
            .max(0.0),
        adjustment_refund: 0.0,
        adjustment_fee: 0.0,
    };

    let total = refund_total(&data, order, &items);

    data.adjustment_refund = round4(amount - total).max(0.0);
    data.adjustment_fee = round4(total - amount).max(0.0);

    Ok(data)
}

/// The grand total the core's refund of `data` comes to.
fn refund_total(data: &NewRefundItems, order: &Order, items: &[OrderItem]) -> f64 {
    let (mut subtotal, mut discount, mut tax) = (0.0, 0.0, 0.0);

    for (item_id, qty) in &data.items {
        let Some(item) = items.iter().find(|item| item.id == *item_id) else {
            continue;
        };

        let qty = f64::from(*qty);
        let ordered = f64::from(item.qty_ordered.unwrap_or(0));

        if qty == 0.0 || ordered == 0.0 {
            continue;
        }

        subtotal += number(Some(&item.base_price)) * qty;
        discount += number(item.base_discount_amount.as_ref()) / ordered * qty;
        tax += number(item.base_tax_amount.as_ref()) / ordered * qty;
    }

    let shipping_invoiced = number(order.base_shipping_invoiced.as_ref());
    if shipping_invoiced != 0.0 {
        tax += number(Some(&order.base_shipping_tax_amount)) / shipping_invoiced * data.shipping;
    }

    subtotal + tax + data.shipping + data.adjustment_refund - data.adjustment_fee - discount
}

/// `charge.dispute.created` and `charge.dispute.closed`: a comment on the order, once each.
pub async fn dispute(event_type: &str, dispute: &Value) -> laravel::Result<(&'static str, Option<u32>)> {
    let client = Stripe::new(&Settings::load().await?)?;

    let Some(order) = resolve_order(&client, dispute["payment_intent"].as_str()).await? else {
        return Ok(("order_not_found", None));
    };

    let id = display(&dispute["id"]);

    let comment = if event_type == "charge.dispute.created" {
        let amount = dispute["amount"].as_i64().unwrap_or_default();
        let amount = match dispute["currency"].as_str().and_then(Currency::of) {
            Some(currency) => currency.format(amount),
            None => amount.to_string(),
        };

        lang::get_with(
            "app.webhook.dispute-opened",
            &[
                ("amount", &amount),
                ("reason", &display(&dispute["reason"]).replace('_', " ")),
                ("id", &id),
            ],
        )
    } else {
        lang::get_with(
            "app.webhook.dispute-closed",
            &[("status", &display(&dispute["status"]).replace('_', " ")), ("id", &id)],
        )
    };

    let outcome = if add_comment(&order, &comment).await? {
        "dispute_recorded"
    } else {
        "dispute_already_recorded"
    };

    Ok((outcome, Some(order.id)))
}

/// The order a payment intent paid for: one the plugin settled, one the storefront's built-in
/// method placed, or one placed now from the built-in method's paid session when its return and
/// webhook never came.
async fn resolve_order(client: &Stripe, payment_intent: Option<&str>) -> laravel::Result<Option<Order>> {
    let Some(payment_intent) = payment_intent.filter(|id| !id.is_empty()) else {
        return Ok(None);
    };

    let payment = StripePayment::query()
        .filter(StripePayment::payment_intent.eq(payment_intent))
        .first()
        .await?;

    if let Some(payment) = payment {
        return Order::find(crate::payments::order_id(&payment)?).await;
    }

    let transaction = OrderTransaction::query()
        .filter(OrderTransaction::transaction_id.eq(payment_intent))
        .filter(OrderTransaction::payment_method.eq(CODE))
        .first()
        .await?;

    if let Some(transaction) = transaction {
        return Order::find(transaction.order_id).await;
    }

    let Some(session) = client.find_session(payment_intent).await? else {
        return Ok(None);
    };

    legacy::place_order(client, &session).await
}

fn number(value: Option<&Decimal>) -> f64 {
    value.and_then(Decimal::to_f64).unwrap_or(0.0)
}

fn round4(amount: f64) -> f64 {
    (amount * 10_000.0).round() / 10_000.0
}
