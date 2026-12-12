//! Stripe's REST API (`/v1`): the requests the plugin sends, form encoded as Stripe's own
//! libraries send them, with the secret key, a pinned `Stripe-Version` and, for every request that
//! creates something, an `Idempotency-Key`; and the signed webhooks it receives.

use hmac::{Hmac, KeyInit, Mac};
use laravel::http::client;
use laravel::prelude::*;
use serde::Deserialize;
use serde_json::Value;
use sha2::Sha256;

use crate::config::{API_VERSION, SecretKey, Settings};

/// A Checkout Session as the API returns it.
#[derive(Clone, Debug, Deserialize)]
pub struct Session {
    pub id: String,
    pub url: Option<String>,
    /// `open`, `complete` or `expired`.
    pub status: Option<String>,
    /// `paid`, `unpaid` or `no_payment_required`.
    pub payment_status: Option<String>,
    pub amount_total: Option<i64>,
    pub currency: Option<String>,
    pub client_reference_id: Option<String>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub livemode: bool,
    pub expires_at: Option<i64>,
    /// The payment intent's id, or the payment intent itself when it was expanded.
    #[serde(default)]
    pub payment_intent: Value,
}

impl Session {
    /// The id of the payment intent the session took the payment with.
    pub fn payment_intent_id(&self) -> Option<&str> {
        match &self.payment_intent {
            Value::String(id) => Some(id.as_str()),
            Value::Object(intent) => intent.get("id").and_then(Value::as_str),
            _ => None,
        }
        .filter(|id| !id.is_empty())
    }

    pub fn metadata_text(&self, key: &str) -> Option<String> {
        match &self.metadata[key] {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }
}

/// Why a request to Stripe gave no answer the plugin can use.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// Stripe refused the request; sending it again cannot succeed.
    #[error("Stripe refused the request with HTTP {status} ({kind}): {message}")]
    Refused { status: u16, kind: String, message: String },
    /// No answer, or one that says nothing about the request: it may have been carried out.
    #[error("Stripe's answer is unknown: {0}")]
    Uncertain(String),
    /// No secret key is configured.
    #[error("Stripe is not configured.")]
    NotConfigured,
}

impl ApiError {
    /// Stripe answered that the object does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Refused { status: 404, .. })
            || matches!(self, Self::Refused { kind, .. } if kind == "resource_missing")
    }
}

/// A client of the configured account.
pub struct Stripe {
    base: String,
    key: SecretKey,
}

impl std::fmt::Debug for Stripe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Stripe")
            .field("base", &self.base)
            .field("key", &self.key)
            .finish()
    }
}

impl Stripe {
    pub fn new(settings: &Settings) -> Result<Self, ApiError> {
        Ok(Self {
            base: settings.api_base.clone(),
            key: settings.secret_key.clone().ok_or(ApiError::NotConfigured)?,
        })
    }

    pub fn key(&self) -> &SecretKey {
        &self.key
    }

    /// `POST /v1/coupons`: the one-time coupon that takes the order's discount off.
    pub async fn create_coupon(&self, parameters: &Value, idempotency_key: &str) -> Result<Value, ApiError> {
        self.post("/v1/coupons", parameters, idempotency_key).await
    }

    /// `POST /v1/checkout/sessions` under the attempt's idempotency key, so a resend after an
    /// unknown answer gets the same session back instead of a second one.
    pub async fn create_session(&self, parameters: &Value, idempotency_key: &str) -> Result<Session, ApiError> {
        let session: Session = decode_value(self.post("/v1/checkout/sessions", parameters, idempotency_key).await?)?;

        if session.id.is_empty() {
            return Err(ApiError::Uncertain("the answer names no session".into()));
        }

        Ok(session)
    }

    /// `GET /v1/checkout/sessions/{id}` with its payment intent expanded: what Stripe holds now.
    pub async fn retrieve_session(&self, id: &str) -> Result<Session, ApiError> {
        let id = path_segment(id).ok_or_else(|| ApiError::Refused {
            status: 404,
            kind: "resource_missing".into(),
            message: "not a session id".into(),
        })?;
        let session: Session = decode_value(
            self.get(
                &format!("/v1/checkout/sessions/{id}"),
                &serde_json::json!({ "expand": ["payment_intent"] }),
            )
            .await?,
        )?;

        if session.id != id {
            return Err(ApiError::Uncertain("the answer is of another session".into()));
        }

        Ok(session)
    }

    /// `GET /v1/checkout/sessions?payment_intent=`: the session a payment intent was taken
    /// through, for orders the storefront's built-in method placed.
    pub async fn find_session(&self, payment_intent: &str) -> Result<Option<Session>, ApiError> {
        let list = self
            .get(
                "/v1/checkout/sessions",
                &serde_json::json!({ "payment_intent": payment_intent, "limit": 1 }),
            )
            .await?;

        match list["data"].as_array().and_then(|data| data.first()) {
            Some(session) => Ok(Some(decode_value(session.clone())?)),
            None => Ok(None),
        }
    }

    /// `GET /v1/charges/{id}`: a charge as Stripe holds it now.
    pub async fn retrieve_charge(&self, id: &str) -> Result<Value, ApiError> {
        let id = path_segment(id).ok_or_else(|| ApiError::Refused {
            status: 404,
            kind: "resource_missing".into(),
            message: "not a charge id".into(),
        })?;
        let charge = self.get(&format!("/v1/charges/{id}"), &Value::Null).await?;

        if charge["id"].as_str() != Some(id) {
            return Err(ApiError::Uncertain("the answer is of another charge".into()));
        }

        Ok(charge)
    }

    async fn post(&self, path: &str, parameters: &Value, idempotency_key: &str) -> Result<Value, ApiError> {
        let response = client::post(format!("{}{path}", self.base))
            .token(self.key.key.as_str())
            .header("Stripe-Version", API_VERSION)
            .header("Idempotency-Key", idempotency_key)
            .accept_json()
            .body(form_encode(parameters), "application/x-www-form-urlencoded")
            .timeout(30.seconds())
            .await;

        decode(response)
    }

    async fn get(&self, path: &str, parameters: &Value) -> Result<Value, ApiError> {
        let query = form_encode(parameters);
        let url = if query.is_empty() {
            format!("{}{path}", self.base)
        } else {
            format!("{}{path}?{query}", self.base)
        };

        let response = client::get(url)
            .token(self.key.key.as_str())
            .header("Stripe-Version", API_VERSION)
            .accept_json()
            .timeout(20.seconds())
            .await;

        decode(response)
    }
}

fn decode(response: Result<client::Response, client::Error>) -> Result<Value, ApiError> {
    let response = response.map_err(|error| ApiError::Uncertain(error.to_string()))?;
    let status = response.status().as_u16();
    let body: Value = response.json().unwrap_or(Value::Null);

    if response.successful() {
        return match body {
            Value::Object(_) => Ok(body),
            _ => Err(ApiError::Uncertain(format!("HTTP {status} without a JSON object"))),
        };
    }

    let error = &body["error"];
    let kind = error["code"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .unwrap_or_default()
        .to_owned();
    let message = error["message"].as_str().unwrap_or_default().to_owned();

    // A conflict is an idempotent request still in flight; 429 and 5xx may have been carried out.
    if response.server_error() || matches!(status, 409 | 429) || error["type"] == "api_error" {
        return Err(ApiError::Uncertain(format!("HTTP {status} {kind}")));
    }

    Err(ApiError::Refused { status, kind, message })
}

fn decode_value<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|error| ApiError::Uncertain(error.to_string()))
}

/// An id as Stripe forms them (`cs_test_a1B2`), else `None`.
pub fn path_segment(id: &str) -> Option<&str> {
    (!id.is_empty() && id.len() <= 255 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then_some(id)
}

/// Parameters in Stripe's form encoding: `line_items[0][price_data][currency]=usd`.
pub fn form_encode(parameters: &Value) -> String {
    let mut pairs = Vec::new();

    if let Value::Object(map) = parameters {
        for (key, value) in map {
            flatten(key, value, &mut pairs);
        }
    }

    pairs
        .into_iter()
        .map(|(key, value)| format!("{}={}", percent_encode(&key), percent_encode(&value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn flatten(prefix: &str, value: &Value, pairs: &mut Vec<(String, String)>) {
    match value {
        Value::Null => {}
        Value::Bool(flag) => pairs.push((prefix.to_owned(), flag.to_string())),
        Value::Number(number) => pairs.push((prefix.to_owned(), number.to_string())),
        Value::String(text) => pairs.push((prefix.to_owned(), text.clone())),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                flatten(&format!("{prefix}[{index}]"), item, pairs);
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                flatten(&format!("{prefix}[{key}]"), item, pairs);
            }
        }
    }
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());

    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }

    out
}

/// `Stripe-Signature`'s check: one of the header's `v1` signatures is the HMAC-SHA256, under the
/// endpoint's signing secret, of `{t}.{payload}`, and `t` is within the tolerance of `now`.
pub fn verify_signature(payload: &[u8], header: &str, secret: &str, now: i64, tolerance: i64) -> bool {
    let mut timestamp = None;
    let mut signatures = Vec::new();

    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", value)) => timestamp = value.trim().parse::<i64>().ok(),
            Some(("v1", value)) => signatures.push(value.trim()),
            _ => {}
        }
    }

    let Some(timestamp) = timestamp else {
        return false;
    };

    if secret.is_empty() || (now - timestamp).abs() > tolerance {
        return false;
    }

    signatures.into_iter().any(|signature| {
        let Ok(given) = hex::decode(signature) else {
            return false;
        };
        let mut mac =
            <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
        mac.update(timestamp.to_string().as_bytes());
        mac.update(b".");
        mac.update(payload);

        mac.verify_slice(&given).is_ok()
    })
}

/// The `Stripe-Signature` header Stripe would send for the payload at `timestamp`.
pub fn sign(payload: &[u8], secret: &str, timestamp: i64) -> String {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(payload);

    format!("t={timestamp},v1={}", hex::encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn encodes_nested_parameters_as_stripe_reads_them() {
        let encoded = form_encode(&json!({
            "mode": "payment",
            "line_items": [{ "price_data": { "currency": "usd", "unit_amount": 1050 }, "quantity": 2 }],
            "metadata": { "reference": "7-a b&c" },
            "skipped": null,
            "flag": true,
        }));

        assert!(encoded.contains("mode=payment"));
        assert!(encoded.contains("line_items%5B0%5D%5Bprice_data%5D%5Bcurrency%5D=usd"));
        assert!(encoded.contains("line_items%5B0%5D%5Bprice_data%5D%5Bunit_amount%5D=1050"));
        assert!(encoded.contains("line_items%5B0%5D%5Bquantity%5D=2"));
        assert!(encoded.contains("metadata%5Breference%5D=7-a%20b%26c"));
        assert!(encoded.contains("flag=true"));
        assert!(!encoded.contains("skipped"));
    }

    #[test]
    fn verifies_signatures_within_the_tolerance_only() {
        let payload = br#"{"id":"evt_1","object":"event"}"#;
        let header = sign(payload, "whsec_one", 1_000);

        assert!(verify_signature(payload, &header, "whsec_one", 1_100, 300));
        assert!(!verify_signature(payload, &header, "whsec_two", 1_100, 300));
        assert!(!verify_signature(&payload[1..], &header, "whsec_one", 1_100, 300));
        assert!(!verify_signature(payload, &header, "whsec_one", 1_301, 300));
        assert!(!verify_signature(payload, "v1=abc", "whsec_one", 1_000, 300));
        assert!(!verify_signature(payload, "", "whsec_one", 1_000, 300));
        assert!(!verify_signature(payload, &header, "", 1_000, 300));

        let rotated = format!("{header},v1=00ff");
        assert!(verify_signature(payload, &rotated, "whsec_one", 1_000, 300));
        let rotated = format!("t=1000,v1=00ff,{}", header.split(',').nth(1).unwrap());
        assert!(verify_signature(payload, &rotated, "whsec_one", 1_000, 300));
    }

    #[test]
    fn signs_the_header_it_verifies() {
        // The scheme: HMAC-SHA256 under the secret of `{t}.{payload}`, hex encoded.
        let payload = b"{\n  \"id\": \"evt_test_webhook\",\n  \"object\": \"event\"\n}";
        let header = "t=1492774577,v1=".to_owned()
            + &{
                let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(b"whsec_test").unwrap();
                mac.update(b"1492774577.");
                mac.update(payload);
                hex::encode(mac.finalize().into_bytes())
            };

        assert!(verify_signature(payload, &header, "whsec_test", 1_492_774_577, 300));
        assert_eq!(sign(payload, "whsec_test", 1_492_774_577), header);
    }

    #[test]
    fn keeps_ids_to_their_characters() {
        assert_eq!(path_segment("cs_test_a1B2"), Some("cs_test_a1B2"));
        assert_eq!(path_segment("../x"), None);
        assert_eq!(path_segment(""), None);
    }

    #[test]
    fn reads_the_payment_intent_expanded_or_not() {
        let session: Session = serde_json::from_value(json!({ "id": "cs_1", "payment_intent": "pi_1" })).unwrap();
        assert_eq!(session.payment_intent_id(), Some("pi_1"));
        let session: Session =
            serde_json::from_value(json!({ "id": "cs_1", "payment_intent": { "id": "pi_2" } })).unwrap();
        assert_eq!(session.payment_intent_id(), Some("pi_2"));
        let session: Session = serde_json::from_value(json!({ "id": "cs_1", "payment_intent": null })).unwrap();
        assert_eq!(session.payment_intent_id(), None);
    }
}
