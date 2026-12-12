//! `GET /stripe/pay/{reference}`: where checkout sends the shopper once the order is placed. It
//! sends them on to the payment's open Checkout Session, opening one first when there is none,
//! however often it is visited.

use laravel::prelude::*;

use super::{Status, payment_of, status_page, to_success};
use crate::payments::{Outcome, start};

pub async fn show(Params(reference): Params<String>, session: Session) -> laravel::Result<Response> {
    let payment = payment_of(&reference).await?;

    let status = match start(&payment).await? {
        Outcome::Redirect(url) => return Ok(Redirect::to(url).status(303).into_response()),
        Outcome::Paid => return to_success(&session, &payment),
        Outcome::Processing => Status {
            kind: "processing",
            title: "app.pay.processing-title",
            text: "app.pay.processing",
            refresh: Some(route!(show, reference.as_str())?),
            pay: false,
        },
        Outcome::Waiting => Status {
            kind: "waiting",
            title: "app.pay.waiting-title",
            text: "app.pay.waiting",
            refresh: Some(route!(show, reference.as_str())?),
            pay: false,
        },
        Outcome::Failed => Status {
            kind: "failed",
            title: "app.pay.failed-title",
            text: "app.pay.failed",
            refresh: None,
            pay: true,
        },
        Outcome::Unavailable => Status {
            kind: "unavailable",
            title: "app.pay.unavailable-title",
            text: "app.pay.unavailable",
            refresh: None,
            pay: false,
        },
    };

    status_page(&payment, status).await
}
