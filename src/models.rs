//! The plugin's records: the Stripe payment of an order, each Checkout Session opened for it,
//! and the webhook events already handled.
//!
//! Three states stay apart: the order's status belongs to the core (`pending_payment`, then
//! `processing`), the payment's state says whether the order is paid, and each session keeps the
//! status Stripe last gave it.

use laravel::model::model;
use laravel::time::Timestamp;

/// The payment of one order through Stripe Checkout.
#[model(table = "stripe_payments")]
pub struct StripePayment {
    pub id: i64,
    pub order_id: i32,
    /// The reference in the shopper's payment links, `{order id}-{uuid}`.
    pub reference: String,
    /// The amount in the currency's smallest unit, as Stripe counts it.
    pub amount: i64,
    /// The order's currency, upper case.
    pub currency: String,
    /// `test` or `live`: the mode of the key the payment was opened with.
    pub mode: String,
    #[default]
    pub state: String,
    pub current_session_id: Option<i64>,
    pub paid_session_id: Option<i64>,
    pub payment_intent: Option<String>,
    pub paid_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

impl StripePayment {
    pub const AWAITING: &str = "awaiting";
    pub const PAID: &str = "paid";

    pub fn is_paid(&self) -> bool {
        self.state == Self::PAID
    }

    pub fn is_live(&self) -> bool {
        self.mode == "live"
    }
}

/// One Checkout Session requested for the payment, under its own idempotency key.
#[model(table = "stripe_checkout_sessions")]
pub struct StripeCheckoutSession {
    pub id: i64,
    pub payment_id: i64,
    pub order_id: i32,
    pub number: i32,
    pub idempotency_key: String,
    /// Stripe's `cs_…` id, once Stripe answered.
    pub session_id: Option<String>,
    /// The one-time coupon carrying the order's discount.
    pub coupon_id: Option<String>,
    pub status: String,
    pub payment_status: Option<String>,
    pub url: Option<String>,
    /// When Stripe expires the session, in Unix seconds.
    pub expires_at: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The status of a session: the plugin's own while the request is out, Stripe's afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    /// The request is being sent.
    Sending,
    /// The request went out and no usable answer came back: it is sent again under the same key.
    Uncertain,
    /// Stripe refused the request, or the payment failed; the shopper may start a new session.
    Failed,
    Open,
    Complete,
    Expired,
}

impl SessionStatus {
    pub const ALL: [Self; 6] = [
        Self::Sending,
        Self::Uncertain,
        Self::Failed,
        Self::Open,
        Self::Complete,
        Self::Expired,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sending => "sending",
            Self::Uncertain => "uncertain",
            Self::Failed => "failed",
            Self::Open => "open",
            Self::Complete => "complete",
            Self::Expired => "expired",
        }
    }

    pub fn parse(status: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|candidate| candidate.as_str() == status)
    }

    /// The request is out or unanswered: it is resent, not replaced.
    pub fn is_unanswered(self) -> bool {
        matches!(self, Self::Sending | Self::Uncertain)
    }

    /// The shopper cannot pay through the session any more.
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Failed | Self::Expired)
    }
}

impl StripeCheckoutSession {
    pub fn state(&self) -> SessionStatus {
        SessionStatus::parse(&self.status).unwrap_or(SessionStatus::Uncertain)
    }
}

/// A webhook event the plugin handled, kept so a redelivery is answered without handling it again.
#[model(table = "stripe_events")]
pub struct StripeEvent {
    pub id: i64,
    pub event_id: String,
    pub r#type: String,
    pub livemode: bool,
    pub order_id: Option<i32>,
    pub outcome: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}
