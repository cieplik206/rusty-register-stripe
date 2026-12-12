//! `GET /stripe/payment/{id}`: the address of Laravel Cashier's payment page, which the storefront
//! answered because Bagisto's `laravel/cashier` dependency registers it (`cashier.payment`).
//!
//! The storefront never took Cashier payments (no billable model), so the page never rendered:
//! it refused a `redirect` to another host with a 403 and failed for every payment intent. The
//! plugin keeps the address and the redirect check, and answers without calling Stripe: a payment
//! intent of a payment the plugin opened leads to that payment's page, anything else is a 404.
//! Like Cashier's route, it runs without the session, cookies or CSRF check.

use laravel::prelude::*;
use serde_json::Value;

use crate::models::StripePayment;

/// `cashier.payment`.
pub async fn show(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    verify_redirect_url(&request)?;

    let payment = match crate::client::path_segment(&id) {
        Some(id) => {
            StripePayment::query()
                .filter(StripePayment::payment_intent.eq(id))
                .first()
                .await?
        }
        None => None,
    };

    match payment {
        Some(payment) => Ok(Redirect::to(route!(super::pay::show, payment.reference.as_str())?)
            .status(303)
            .into_response()),
        None => Err(laravel::abort_with(404, "Payment not found.")),
    }
}

/// Cashier's `VerifyRedirectUrl`: a `redirect` to another host is refused.
fn verify_redirect_url(request: &Request) -> laravel::Result<()> {
    let full_url = request.full_url();
    let query = full_url.split_once('?').map(|(_, query)| query).unwrap_or_default();
    let redirect = rusty_register::support::routes::parse_query(query)
        .get("redirect")
        .cloned()
        .unwrap_or(Value::Null);

    let redirect = match redirect {
        Value::String(redirect) if !redirect.is_empty() && redirect != "0" => redirect,
        Value::String(_) | Value::Null => return Ok(()),
        _ => return Err(laravel::abort_with(403, "Redirect host mismatch.")),
    };

    if let Some(host) = url_host(&redirect)
        && !host.eq_ignore_ascii_case(&request.host())
    {
        return Err(laravel::abort_with(403, "Redirect host mismatch."));
    }

    Ok(())
}

/// `parse_url($url)['host']`.
fn url_host(url: &str) -> Option<&str> {
    let after_scheme = match url.split_once(':') {
        Some((scheme, rest))
            if !scheme.is_empty()
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            rest
        }
        _ => url,
    };

    let authority = after_scheme.strip_prefix("//")?;
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = match host.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => host,
    };

    (!host.is_empty()).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_host_of_a_redirect() {
        assert_eq!(url_host("https://shop.test/orders"), Some("shop.test"));
        assert_eq!(url_host("//evil.test:8080/x"), Some("evil.test"));
        assert_eq!(url_host("https://user@evil.test"), Some("evil.test"));
        assert_eq!(url_host("/orders"), None);
        assert_eq!(url_host("orders"), None);
    }
}
