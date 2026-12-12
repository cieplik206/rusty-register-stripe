//! A payment method of these tests only, paid at the shop's counter, for the scenarios where Stripe
//! sits beside another method: the core ships none of its own any more, and the suite depends on
//! no other payment package. Registered in the core's registry as any package registers its method.
//!
//! Its admin section is historical data: the fields of the core's former cash on delivery section
//! (`config('core')` before the core gave up its own methods), verbatim under this method's code, so
//! the plugin's section can still be compared with how the core validated its own methods.

use std::sync::Arc;

use laravel::Application;
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use rusty_register::checkout::cart::Cart;
use rusty_register::models::sales::Order;
use rusty_register::payment::gateways::{self, Gateway, GatewayFuture, Listing};
use rusty_register::support::core::{self, config};
use rusty_register::support::routes;
use rusty_register_stripe::StripeServiceProvider;
use serde_json::{Value, json};

use crate::support::stripe_envs;

/// The method's code, which no real package uses.
pub const CODE: &str = "test_counter";

/// The method's section of the admin panel.
pub const KEY: &str = "sales.payment_methods.test_counter";

pub struct CounterServiceProvider;

impl ServiceProvider for CounterServiceProvider {
    fn register(&self, app: &mut Registrar) {
        gateways::register(app, Arc::new(Counter));
    }

    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        config::set(
            &format!("payment_methods.{CODE}"),
            json!({ "title": "Test counter", "offline": true, "instructions_field": "instructions" }),
        );

        let mut items = match config::get("core") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        items.retain(|item| item["key"] != KEY);
        items.push(section());
        config::set("core", Value::Array(items));

        Ok(())
    }
}

struct Counter;

impl Gateway for Counter {
    fn code(&self) -> &str {
        CODE
    }

    /// On unless the admin panel saved it off for the channel.
    fn is_available<'a>(&'a self, _cart: &'a Cart) -> GatewayFuture<'a, bool> {
        Box::pin(async move {
            Ok(match setting("active").await? {
                Value::Null => true,
                value => config::is_truthy(&value),
            })
        })
    }

    fn listing(&self) -> GatewayFuture<'_, Listing> {
        Box::pin(async move {
            let title = config::display(&setting("title").await?);

            Ok(Listing {
                title: if title.trim().is_empty() {
                    "Test counter".to_owned()
                } else {
                    title
                },
                description: config::display(&setting("description").await?),
                image: String::new(),
                sort: config::display(&setting("sort").await?).trim().parse().unwrap_or(2),
            })
        })
    }

    /// Paid outside the store: the standard confirmation.
    fn checkout_redirect<'a>(&'a self, _order: &'a Order) -> GatewayFuture<'a, String> {
        Box::pin(async move { routes::url("shop.checkout.onepage.success", vec![]) })
    }
}

async fn setting(field: &str) -> laravel::Result<Value> {
    Ok(core::load().await?.config_data(&format!("{KEY}.{field}")))
}

/// The core's former `sales.payment_methods.cashondelivery` section, under this method's key.
fn section() -> Value {
    let labels = "admin::app.configuration.index.sales.payment-methods";
    let statuses = |values: &[(&str, &str)]| -> Value {
        values
            .iter()
            .map(|(title, value)| json!({ "title": format!("{labels}.{title}"), "value": value }))
            .collect()
    };

    json!({
        "key": KEY,
        "name": "Test counter",
        "sort": 8,
        "fields": [
            { "name": "active", "title": format!("{labels}.status"), "type": "boolean", "channel_based": true, "locale_based": false },
            { "name": "title", "title": format!("{labels}.title"), "type": "text", "depends": "active:1", "validation": "required_if:active,1", "channel_based": true, "locale_based": true },
            { "name": "description", "title": format!("{labels}.description"), "type": "textarea", "depends": "active:1", "channel_based": true, "locale_based": true },
            { "name": "image", "title": format!("{labels}.logo"), "type": "image", "info": format!("{labels}.logo-information"), "depends": "active:1", "channel_based": true, "locale_based": false, "validation": "mimes:bmp,jpeg,jpg,png,webp" },
            { "name": "instructions", "title": format!("{labels}.instructions"), "type": "textarea", "depends": "active:1", "channel_based": true, "locale_based": true },
            { "name": "generate_invoice", "title": format!("{labels}.generate-invoice"), "type": "boolean", "depends": "active:1", "channel_based": true, "locale_based": false },
            { "name": "invoice_status", "title": format!("{labels}.set-invoice-status"), "depends": "active:1", "type": "select",
              "options": statuses(&[("pending", "pending"), ("paid", "paid")]),
              "info": format!("{labels}.generate-invoice-applicable"), "channel_based": true, "locale_based": false },
            { "name": "order_status", "title": format!("{labels}.set-order-status"), "type": "select", "depends": "active:1",
              "options": statuses(&[("pending", "pending"), ("pending-payment", "pending_payment"), ("processing", "processing")]),
              "info": format!("{labels}.generate-invoice-applicable"), "channel_based": true, "locale_based": false },
            { "name": "sort", "title": format!("{labels}.sort-order"), "type": "number", "depends": "active:1", "validation": "required_if:active,1|integer|min:1", "channel_based": true, "locale_based": false },
        ],
    })
}

fn storefront(envs: &[(&str, &str)]) -> Application {
    rusty_register::testing::configure()
        .with_providers(|providers| {
            providers.add(StripeServiceProvider);
            providers.add(CounterServiceProvider);
        })
        .with_envs(stripe_envs(envs))
        .create()
}

/// Stripe switched on, with keys, beside the counter.
pub fn beside_stripe() -> Application {
    storefront(&[])
}

/// Stripe installed but not switched on, beside the counter.
pub fn beside_disabled_stripe() -> Application {
    storefront(&[("STRIPE_ENABLED", "false")])
}
