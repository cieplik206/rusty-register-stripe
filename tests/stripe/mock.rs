//! A local stand-in for Stripe's API over real HTTP: the plugin's client talks to it as it would
//! to `api.stripe.com`. It checks the secret key and the pinned `Stripe-Version`, decodes Stripe's
//! form encoding, replays answers per idempotency key (and refuses a key reused with other
//! parameters, as Stripe does), totals each session from its lines and coupon, and lets a test
//! play the shopper and the bank: pay a session, leave its payment processing, fail it, expire
//! it, refund or dispute its charge, change what Stripe reports, or lose an answer on the way back.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Fictitious keys of the test double; no Stripe account has them.
pub const TEST_KEY: &str = "sk_test_mock_plugin_suite_000000";
pub const LIVE_KEY: &str = "sk_live_mock_plugin_suite_000000";
pub const WEBHOOK_SECRET: &str = "whsec_mock_plugin_suite_000000";

/// Where the double's Checkout pages live.
pub const CHECKOUT: &str = "http://checkout.stripe.test/c/pay/";

/// The one server of the test binary, started on first use.
pub static STRIPE: LazyLock<Mock> = LazyLock::new(Mock::start);

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub idempotency_key: Option<String>,
    pub params: Value,
}

#[derive(Default)]
struct State {
    sessions: Vec<Value>,
    coupons: HashMap<String, Value>,
    charges: Vec<Value>,
    answers: HashMap<String, (String, u16, String)>,
    requests: Vec<Recorded>,
    /// Payment references whose next session request is carried out and its answer lost.
    lose_answer: Vec<String>,
    /// Payment references whose next session request Stripe refuses with the status.
    refuse: Vec<(String, u16)>,
    counter: usize,
}

pub struct Mock {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl Mock {
    fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let (sender, receiver) = std::sync::mpsc::channel();
        let shared = Arc::clone(&state);

        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("the mock's runtime starts");

            runtime.block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.expect("the mock binds a port");
                sender
                    .send(listener.local_addr().expect("the mock has an address"))
                    .expect("the test waits for the mock");

                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        continue;
                    };
                    let state = Arc::clone(&shared);
                    tokio::spawn(async move { serve(stream, state).await });
                }
            });
        });

        let address = receiver.recv().expect("the mock starts");

        Self {
            url: format!("http://{address}"),
            state,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sessions opened for a payment reference.
    pub fn sessions_of(&self, reference: &str) -> Vec<Value> {
        self.state()
            .sessions
            .iter()
            .filter(|session| session["client_reference_id"] == reference)
            .cloned()
            .collect()
    }

    pub fn session(&self, id: &str) -> Value {
        self.state()
            .sessions
            .iter()
            .find(|session| session["id"] == id)
            .cloned()
            .expect("Stripe holds the session")
    }

    /// Every request to a method and path.
    pub fn requests_to(&self, method: &str, path: &str) -> Vec<Recorded> {
        self.state()
            .requests
            .iter()
            .filter(|request| request.method == method && request.path == path)
            .cloned()
            .collect()
    }

    pub fn coupon(&self, id: &str) -> Value {
        self.state().coupons.get(id).cloned().expect("Stripe holds the coupon")
    }

    /// The shopper pays: the session completes, its payment intent succeeds and its charge exists.
    pub fn pay(&self, id: &str) -> String {
        self.settle(id, "paid", "succeeded")
    }

    /// The shopper pays with a delayed method: the session completes, the payment is processing.
    pub fn pay_later(&self, id: &str) -> String {
        self.settle(id, "unpaid", "processing")
    }

    /// The delayed payment succeeds.
    pub fn succeed(&self, id: &str) {
        self.settle(id, "paid", "succeeded");
    }

    fn settle(&self, id: &str, payment_status: &str, intent_status: &str) -> String {
        let mut state = self.state();
        state.counter += 1;
        let number = state.counter;
        let session = state
            .sessions
            .iter_mut()
            .find(|session| session["id"] == id)
            .expect("Stripe holds the session");

        let intent_id = session["payment_intent"]["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("pi_test_mock_{number}"));
        let amount = session["amount_total"].clone();
        let currency = session["currency"].clone();
        let livemode = session["livemode"].clone();

        session["status"] = json!("complete");
        session["payment_status"] = json!(payment_status);
        session["payment_intent"] = json!({
            "id": intent_id,
            "object": "payment_intent",
            "status": intent_status,
            "amount": amount,
            "amount_received": if intent_status == "succeeded" { amount.clone() } else { json!(0) },
            "currency": currency,
            "livemode": livemode,
        });

        if intent_status == "succeeded" && !state.charges.iter().any(|charge| charge["payment_intent"] == intent_id) {
            state.charges.push(json!({
                "id": format!("ch_test_mock_{number}"),
                "object": "charge",
                "payment_intent": intent_id,
                "amount": amount,
                "amount_refunded": 0,
                "refunded": false,
                "currency": currency,
                "livemode": livemode,
            }));
        }

        intent_id
    }

    /// The session expires unpaid.
    pub fn expire(&self, id: &str) {
        self.change(id, |session| session["status"] = json!("expired"));
    }

    /// Changes what Stripe reports for a session.
    pub fn change(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut state = self.state();
        let session = state
            .sessions
            .iter_mut()
            .find(|session| session["id"] == id)
            .expect("Stripe holds the session");
        change(session);
    }

    /// A session opened outside the plugin, such as by the storefront's built-in method.
    pub fn insert_session(&self, session: Value) {
        self.state().sessions.push(session);
    }

    /// The charge of a payment intent.
    pub fn charge_of(&self, intent: &str) -> Value {
        self.state()
            .charges
            .iter()
            .find(|charge| charge["payment_intent"] == intent)
            .cloned()
            .expect("Stripe holds the charge")
    }

    /// A charge of a payment intent the storefront's built-in method took.
    pub fn insert_charge(&self, charge: Value) {
        self.state().charges.push(charge);
    }

    /// Refunds `amount` more of the charge of the payment intent; returns the charge.
    pub fn refund(&self, intent: &str, amount: i64) -> Value {
        let mut state = self.state();
        let charge = state
            .charges
            .iter_mut()
            .find(|charge| charge["payment_intent"] == intent)
            .expect("Stripe holds the charge");
        let refunded = charge["amount_refunded"].as_i64().unwrap_or(0) + amount;
        charge["amount_refunded"] = json!(refunded);
        charge["refunded"] = json!(refunded >= charge["amount"].as_i64().unwrap_or(0));
        charge.clone()
    }

    /// The next session request for the payment reference is carried out and its answer never
    /// arrives. Keyed by reference, so tests running side by side never take each other's.
    pub fn lose_next_answer(&self, reference: &str) {
        self.state().lose_answer.push(reference.to_owned());
    }

    /// The next session request for the payment reference is refused with the status.
    pub fn refuse_next(&self, reference: &str, status: u16) {
        self.state().refuse.push((reference.to_owned(), status));
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: String,
}

async fn serve(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let Some(request) = read(&mut stream).await else { return };

    let (status, body) = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        match answer(&mut state, &request) {
            Some(answer) => answer,
            None => return,
        }
    };

    let response = format!(
        "HTTP/1.1 {status} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        if status < 300 { "OK" } else { "Error" },
        body.len(),
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read(stream: &mut TcpStream) -> Option<Request> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 8192];

    let head_end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
    };

    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let method = start.next()?.to_owned();
    let target = start.next()?.to_owned();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();

    let length: usize = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let mut body = buffer[head_end + 4..].to_vec();

    while body.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }

    Some(Request {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
        body: String::from_utf8_lossy(&body).to_string(),
    })
}

fn error(status: u16, kind: &str, code: Option<&str>, message: &str) -> Option<(u16, String)> {
    Some((
        status,
        json!({ "error": { "type": kind, "code": code, "message": message } }).to_string(),
    ))
}

/// Stripe's answer, or `None` for an answer lost on the way back.
fn answer(state: &mut State, request: &Request) -> Option<(u16, String)> {
    let header = |name: &str| request.headers.get(name).cloned();
    let livemode = match header("authorization").as_deref() {
        Some(value) if value == format!("Bearer {TEST_KEY}") => false,
        Some(value) if value == format!("Bearer {LIVE_KEY}") => true,
        _ => return error(401, "invalid_request_error", None, "Invalid API Key provided."),
    };

    if header("stripe-version").as_deref() != Some(rusty_register_stripe::config::API_VERSION) {
        return error(400, "invalid_request_error", None, "Unpinned API version.");
    }

    let params = parse_str(if request.method == "GET" {
        &request.query
    } else {
        &request.body
    });
    let idempotency_key = header("idempotency-key");

    state.requests.push(Recorded {
        method: request.method.clone(),
        path: request.path.clone(),
        idempotency_key: idempotency_key.clone(),
        params: params.clone(),
    });

    let reference = params["client_reference_id"].as_str().unwrap_or_default().to_owned();
    let for_session = request.method == "POST" && request.path == "/v1/checkout/sessions";

    if let Some(position) = state
        .refuse
        .iter()
        .position(|(refused, _)| for_session && *refused == reference)
    {
        let (_, status) = state.refuse.remove(position);
        return error(
            status,
            "invalid_request_error",
            Some("parameter_invalid"),
            "Refused by the test.",
        );
    }

    if request.method == "POST" {
        let Some(key) = idempotency_key else {
            return error(
                400,
                "invalid_request_error",
                None,
                "The plugin always sends an Idempotency-Key.",
            );
        };

        if let Some((body, status, answer)) = state.answers.get(&key) {
            if *body != request.body {
                return error(
                    400,
                    "idempotency_error",
                    None,
                    "Keys for idempotent requests can only be used with the same parameters they were first used with.",
                );
            }
            return Some((*status, answer.clone()));
        }

        let (status, answer) = match request.path.as_str() {
            "/v1/coupons" => create_coupon(state, &params, livemode),
            "/v1/checkout/sessions" => create_session(state, &params, livemode),
            _ => error(404, "invalid_request_error", Some("resource_missing"), "No such route.")?,
        };

        state
            .answers
            .insert(key, (request.body.clone(), status, answer.clone()));

        if let Some(position) = state
            .lose_answer
            .iter()
            .position(|lost| for_session && *lost == reference)
        {
            state.lose_answer.remove(position);
            return None;
        }

        return Some((status, answer));
    }

    let path = request.path.as_str();

    if path == "/v1/checkout/sessions" {
        let intent = params["payment_intent"].as_str().unwrap_or_default();
        let data: Vec<Value> = state
            .sessions
            .iter()
            .filter(|session| session["payment_intent"]["id"] == intent || session["payment_intent"] == intent)
            .map(collapse)
            .collect();
        return Some((
            200,
            json!({ "object": "list", "data": data, "has_more": false }).to_string(),
        ));
    }

    if let Some(id) = path.strip_prefix("/v1/checkout/sessions/") {
        return match state.sessions.iter().find(|session| session["id"] == id) {
            Some(session) if session["livemode"] == livemode => {
                let expanded = params["expand"]
                    .as_array()
                    .is_some_and(|expand| expand.contains(&json!("payment_intent")));
                Some((
                    200,
                    if expanded { session.clone() } else { collapse(session) }.to_string(),
                ))
            }
            _ => error(
                404,
                "invalid_request_error",
                Some("resource_missing"),
                "No such checkout.session.",
            ),
        };
    }

    if let Some(id) = path.strip_prefix("/v1/charges/") {
        return match state.charges.iter().find(|charge| charge["id"] == id) {
            Some(charge) => Some((200, charge.to_string())),
            None => error(
                404,
                "invalid_request_error",
                Some("resource_missing"),
                "No such charge.",
            ),
        };
    }

    error(404, "invalid_request_error", Some("resource_missing"), "No such route.")
}

/// The session with its payment intent as an id, as Stripe answers without `expand`.
fn collapse(session: &Value) -> Value {
    let mut session = session.clone();
    if let Some(id) = session["payment_intent"]["id"].as_str().map(str::to_owned) {
        session["payment_intent"] = json!(id);
    }
    session
}

fn create_coupon(state: &mut State, params: &Value, livemode: bool) -> (u16, String) {
    let amount_off = number(&params["amount_off"]);

    if amount_off <= 0 || params["currency"].as_str().unwrap_or_default().len() != 3 || params["duration"] != "once" {
        return (
            400,
            json!({ "error": { "type": "invalid_request_error", "message": "Invalid coupon." } }).to_string(),
        );
    }

    state.counter += 1;
    let coupon = json!({
        "id": format!("co_mock_{}", state.counter),
        "object": "coupon",
        "amount_off": amount_off,
        "currency": params["currency"],
        "duration": "once",
        "max_redemptions": number(&params["max_redemptions"]),
        "livemode": livemode,
    });
    state
        .coupons
        .insert(coupon["id"].as_str().unwrap().to_owned(), coupon.clone());

    (200, coupon.to_string())
}

fn create_session(state: &mut State, params: &Value, livemode: bool) -> (u16, String) {
    let invalid = |message: &str| {
        (
            400,
            json!({ "error": { "type": "invalid_request_error", "code": "parameter_invalid", "message": message } })
                .to_string(),
        )
    };

    let lines = params["line_items"].as_array().cloned().unwrap_or_default();
    if lines.is_empty() || lines.len() > 100 {
        return invalid("line_items");
    }

    let currency = lines[0]["price_data"]["currency"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let mut total = 0;

    for line in &lines {
        let unit = number(&line["price_data"]["unit_amount"]);
        let quantity = number(&line["quantity"]);

        if line["price_data"]["currency"] != currency.as_str()
            || unit < 0
            || quantity < 1
            || line["price_data"]["product_data"]["name"]
                .as_str()
                .unwrap_or_default()
                .is_empty()
        {
            return invalid("line_items");
        }

        total += unit * quantity;
    }

    if let Some(coupon) = params["discounts"][0]["coupon"].as_str() {
        let Some(coupon) = state.coupons.get(coupon) else {
            return invalid("discounts");
        };
        if coupon["currency"] != currency.as_str() || coupon["livemode"] != livemode {
            return invalid("discounts");
        }
        total -= coupon["amount_off"].as_i64().unwrap_or(0);
    }

    let success_url = params["success_url"].as_str().unwrap_or_default();
    if total < 50 || params["mode"] != "payment" || !success_url.contains("{CHECKOUT_SESSION_ID}") {
        return invalid("amount or urls");
    }

    state.counter += 1;
    let id = format!("cs_{}_mock_{}", if livemode { "live" } else { "test" }, state.counter);
    let session = json!({
        "id": id,
        "object": "checkout.session",
        "url": format!("{CHECKOUT}{id}"),
        "status": "open",
        "payment_status": "unpaid",
        "amount_total": total,
        "currency": currency,
        "client_reference_id": params["client_reference_id"],
        "customer_email": params["customer_email"],
        "metadata": params["metadata"],
        "livemode": livemode,
        "expires_at": now() + 86_400,
        "payment_intent": null,
        "success_url": success_url,
        "cancel_url": params["cancel_url"],
        "line_items": lines,
        "discounts": params["discounts"],
        "payment_method_types": params["payment_method_types"],
    });
    state.sessions.push(session.clone());

    (200, session.to_string())
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

fn number(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number.as_i64().unwrap_or(0),
        Value::String(text) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

/// Stripe's form encoding back into nested parameters, `a[b][0]=c` into `{"a": {"b": ["c"]}}`.
pub fn parse_str(query: &str) -> Value {
    let mut params = Value::Object(Map::new());

    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key);
        let value = Value::String(decode(value));

        let (base, rest) = match key.find('[') {
            Some(index) => (&key[..index], &key[index..]),
            None => (key.as_str(), ""),
        };
        let mut path = vec![base.to_owned()];
        path.extend(
            rest.trim_start_matches('[')
                .trim_end_matches(']')
                .split("][")
                .filter(|segment| !rest.is_empty() && !segment.is_empty())
                .map(str::to_owned),
        );

        insert(&mut params, &path, value);
    }

    into_lists(params)
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn insert(target: &mut Value, path: &[String], value: Value) {
    let Value::Object(map) = target else {
        return;
    };

    match path {
        [] => {}
        [last] => {
            map.insert(last.clone(), value);
        }
        [first, rest @ ..] => {
            let entry = map.entry(first.clone()).or_insert_with(|| Value::Object(Map::new()));
            insert(entry, rest, value);
        }
    }
}

fn into_lists(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let is_list = !map.is_empty() && (0..map.len()).all(|index| map.contains_key(&index.to_string()));

            if is_list {
                let mut map = map;
                Value::Array(
                    (0..map.len())
                        .map(|index| into_lists(map.remove(&index.to_string()).unwrap_or(Value::Null)))
                        .collect(),
                )
            } else {
                Value::Object(map.into_iter().map(|(key, value)| (key, into_lists(value))).collect())
            }
        }
        other => other,
    }
}
