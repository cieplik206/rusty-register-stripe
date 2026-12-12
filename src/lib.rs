#![recursion_limit = "256"]

//! Stripe Checkout payments for Rusty Register: the `stripe` checkout method, one payment per
//! order the core places, signed webhooks, and the refunds and disputes Stripe reports. Off until
//! `STRIPE_ENABLED` is set.
//!
//! ```no_run
//! # use laravel::Application;
//! Application::configure().with_providers(|providers| {
//!     providers.add(rusty_register::RustyRegisterServiceProvider);
//!     providers.add(rusty_register_stripe::StripeServiceProvider);
//! });
//! ```

pub mod checkout;
pub mod client;
pub mod config;
pub mod gateway;
pub mod http;
pub mod lang;
pub mod legacy;
pub mod models;
pub mod money;
pub mod payments;
pub mod refunds;
pub mod settings;

use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::cookie::EncryptCookies;
use laravel::foundation::ServiceProvider;
use laravel::http::middleware::{PreventRequestForgery, Throttle};
use laravel::session::StartSession;
use rusty_register::http::middleware::shop::{cart_buy_now, shop};
use rusty_register::support::core::config as core_config;

pub use config::StripeConfig;
pub use gateway::StripeGateway;

laravel::db::migrations!(pub fn migrations = "database/migrations");

/// Registers the `stripe` method with checkout, and the plugin's tables, pages, webhook, views
/// and assets.
pub struct StripeServiceProvider;

impl ServiceProvider for StripeServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));
        app.migrations().add(migrations());
        app.views().namespace("stripe", laravel::embed!("resources/views"));
        app.routing().assets("stripe", laravel::embed!("public"));

        app.routing().web(|route| {
            // Laravel Cashier's payment page, outside the session as Cashier registers it.
            route
                .get("/stripe/payment/{id}", http::cashier::show)
                .without_middleware::<EncryptCookies>()
                .without_middleware::<StartSession>()
                .without_middleware::<PreventRequestForgery>();

            route.middleware(shop).group(|route| {
                route
                    .get("/stripe/pay/{reference}", http::pay::show)
                    .middleware(Throttle::per_minute(20).bucket("stripe-pay"));
                route.get("/stripe/success", http::returns::success);
                route.get("/stripe/cancel", http::returns::cancel);
                route.get("/stripe/redirect", http::redirect::show);
            });

            // The only route outside CSRF protection: Stripe signs what it posts.
            route
                .post("/stripe/webhook", http::webhook::store)
                .middleware(cart_buy_now)
                .without_middleware::<PreventRequestForgery>();
        });

        gateway::register(app);
    }

    async fn boot(&self, _app: &laravel::container::Container) -> laravel::Result<()> {
        // The method's section of the admin panel's configuration, which the core no longer
        // declares.
        settings::boot();

        let key = "payment_methods.stripe.title";
        if core_config::get(key).is_none() {
            core_config::set(key, "Stripe".into());
        }

        Ok(())
    }
}
