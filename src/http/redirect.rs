//! `GET /stripe/redirect`, the built-in method's entry point, which opened a Checkout Session for
//! the cart before an order existed. Checkout now places the order first and sends the shopper to
//! `/stripe/pay/{reference}`; a link to the old address leads back to checkout, on the same buy
//! now cart.

use laravel::prelude::*;
use rusty_register::support::routes::{self, Param};

#[laravel::query]
pub struct BuyNow {
    pub buy_now: Option<String>,
}

/// `stripe.standard.redirect`.
pub async fn show(Query(query): Query<BuyNow>) -> laravel::Result<Response> {
    let params = query
        .buy_now
        .filter(|token| !token.is_empty())
        .map(|token| vec![Param::Named("buy_now".into(), token)])
        .unwrap_or_default();

    Ok(Redirect::to(routes::url("shop.checkout.onepage.index", params)?).into_response())
}
