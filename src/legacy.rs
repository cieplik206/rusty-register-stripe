//! Checkout Sessions the storefront's built-in Stripe method opened before the plugin took over:
//! sessions for a cart, with the cart's id and base grand total in their metadata and no order
//! yet. A shopper who paid one comes back to `/stripe/success?session_id=…`, and Stripe still
//! reports it to the webhook; its order is placed once, from the cart, when Stripe's API confirms
//! the session paid for exactly what the cart totals.
//!
//! New payments never take this path: the plugin's sessions carry a `reference` and belong to an
//! order the core placed first.

use laravel::db;
use laravel::model::{create, update};
use rusty_register::models::checkout::Cart as CartModel;
use rusty_register::models::sales::{Order, OrderTransaction};
use rusty_register::sales::{order_creation, transformers};
use rusty_register::support::core;
use serde_json::json;

use crate::client::{Session, Stripe};
use crate::config::CODE;
use crate::money::Currency;
use crate::payments::invoice;

/// The cart a session of the built-in method was opened for, `None` for any other session.
pub fn cart_of(session: &Session) -> Option<u32> {
    if session.metadata.get("reference").is_some() {
        return None;
    }

    session
        .metadata_text("cart_id")
        .and_then(|id| id.trim().parse::<u32>().ok())
        .filter(|id| *id != 0)
}

/// The order of a paid session of the built-in method: placed now from its cart, or the one
/// placed before. `None` when the session is not paid, not of the built-in method, of the other
/// mode, or when the cart changed since the payment started.
pub async fn place_order(client: &Stripe, session: &Session) -> laravel::Result<Option<Order>> {
    let Some(cart_id) = cart_of(session) else {
        return Ok(None);
    };

    if session.payment_status.as_deref() != Some("paid") || session.livemode != client.key().mode.is_live() {
        return Ok(None);
    }

    db::transaction(async |_| {
        let Some(model) = CartModel::query()
            .filter(CartModel::id.eq(cart_id))
            .lock_for_update()
            .first()
            .await?
        else {
            return Ok(None);
        };

        if let Some(order) = Order::query()
            .filter(Order::cart_id.eq(cart_id as i32))
            .first()
            .await?
        {
            return Ok(Some(order));
        }

        if model.is_active != Some(true) && model.is_buy_now != Some(true) {
            return Ok(None);
        }

        let facade = rusty_register::http::cart::cart().await;
        let currency = model.cart_currency_code.clone();
        facade.set_cart(model).await?;

        if let Some(currency) = currency {
            core::current().set_current_currency(&currency);
        }

        facade.collect_totals().await?;

        let Some(model) = facade.get_cart().await? else {
            return Ok(None);
        };

        if !charged_for(&model, session) {
            tracing::warn!(cart_id, session = %session.id, "stripe: the cart changed after its payment started");
            return Ok(None);
        }

        let payment_data = json!({
            "stripe_session_id": session.id,
            "stripe_payment_intent_id": session.payment_intent_id(),
            "stripe_payment_status": session.payment_status,
        });

        let mut data = transformers::order_resource(&model).await?;
        data["payment"]["additional"] = payment_data.clone();

        let mut order = order_creation::create(&data).await?;

        update!(order {
            status: Some(Order::STATUS_PROCESSING.to_owned())
        })
        .await?;

        if order.can_invoice().await? {
            let invoice = invoice(&order).await?;

            create!(OrderTransaction {
                transaction_id: session.payment_intent_id().unwrap_or_default().to_owned(),
                status: session.payment_status.clone(),
                r#type: Some(CODE.to_owned()),
                payment_method: Some(CODE.to_owned()),
                order_id: order.id,
                invoice_id: invoice.id,
                amount: order.base_grand_total.clone(),
                data: Some(payment_data),
            })
            .await?;
        }

        facade.deactivate_cart().await?;

        tracing::info!(order_id = order.id, cart_id, session = %session.id, "stripe: order of an earlier session placed");

        Ok(Some(order))
    })
    .await
}

/// The cart totals what the session's metadata noted, and Stripe charged that total in the cart's
/// base currency. The built-in method rounded each line on its own, so its charge may differ from
/// the total by a unit or two.
fn charged_for(cart: &CartModel, session: &Session) -> bool {
    let Some(noted) = session.metadata_text("base_grand_total") else {
        return false;
    };

    let Some(total) = cart.base_grand_total.as_ref() else {
        return false;
    };

    let Some(currency) = cart.base_currency_code.as_deref().and_then(Currency::of) else {
        return false;
    };

    let same_total = crate::money::to_minor(&noted, 4) == crate::money::to_minor(&total.to_string(), 4);
    let same_charge = session
        .amount_total
        .zip(currency.minor_units(total))
        .is_some_and(|(charged, expected)| (charged - expected).abs() <= 2 * currency.step)
        && session
            .currency
            .as_deref()
            .is_some_and(|code| code.eq_ignore_ascii_case(&currency.code));

    same_total && same_charge
}
