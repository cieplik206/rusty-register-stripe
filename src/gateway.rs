//! The `stripe` method as the core's checkout sees it, registered with its payment gateway
//! registry.

use std::sync::Arc;

use laravel::container::Registrar;
use rusty_register::checkout::cart::Cart;
use rusty_register::models::sales::Order;
use rusty_register::payment::gateways::{self, Gateway, GatewayFuture, Listing};
use rusty_register::support::core::config::{display, is_truthy};
use serde_json::Value;

use crate::config::{CODE, Settings, channel_setting};
use crate::money::Currency;
use crate::{lang, payments};

/// Registers the method with checkout.
pub fn register(app: &Registrar) {
    gateways::register(app, Arc::new(StripeGateway));
}

/// Stripe Checkout, one payment per order.
pub struct StripeGateway;

impl Gateway for StripeGateway {
    fn code(&self) -> &str {
        CODE
    }

    fn is_available<'a>(&'a self, cart: &'a Cart) -> GatewayFuture<'a, bool> {
        Box::pin(async move { is_available(cart).await })
    }

    fn listing(&self) -> GatewayFuture<'_, Listing> {
        Box::pin(listing())
    }

    fn checkout_redirect<'a>(&'a self, order: &'a Order) -> GatewayFuture<'a, String> {
        Box::pin(payments::open(order))
    }
}

/// Switched on with a secret key, not switched off for the channel in the admin panel, and the
/// cart in a currency Stripe charges in, for an amount Stripe takes in one charge.
pub async fn is_available(cart: &Cart) -> laravel::Result<bool> {
    let settings = Settings::load().await?;

    if !settings.enabled || settings.secret_key.is_none() || switched_off().await? {
        return Ok(false);
    }

    let Some(model) = cart.get_cart().await? else {
        return Ok(false);
    };

    let Some(currency) = model.cart_currency_code.as_deref().and_then(Currency::of) else {
        return Ok(false);
    };

    Ok(model
        .grand_total
        .as_ref()
        .and_then(|total| currency.minor_units(total))
        .is_some_and(|amount| currency.accepts(amount)))
}

/// The channel's `active` setting, when the admin panel saved one that is off.
async fn switched_off() -> laravel::Result<bool> {
    Ok(match channel_setting("active").await? {
        Value::Null => false,
        value => !is_truthy(&value),
    })
}

/// The channel's title, description, logo and sort order, the plugin's own where none is set.
pub async fn listing() -> laravel::Result<Listing> {
    let text = async |field: &str, fallback: &str| -> laravel::Result<String> {
        let value = display(&channel_setting(field).await?);

        Ok(if value.trim().is_empty() {
            lang::get(fallback)
        } else {
            value
        })
    };

    let image = match display(&channel_setting("image").await?) {
        path if !path.trim().is_empty() => laravel::storage::url(&path).await?,
        _ => laravel::url::vendor_asset(CODE, "images/stripe.png"),
    };

    Ok(Listing {
        title: text("title", "app.title").await?,
        description: text("description", "app.description").await?,
        image,
        sort: display(&channel_setting("sort").await?).trim().parse().unwrap_or(1),
    })
}
