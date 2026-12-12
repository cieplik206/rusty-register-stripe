//! The storefront the tests shop in: the core and this plugin only, a channel selling in one
//! currency, a simple product created through the admin catalog, and a guest who checks out
//! through the storefront's API.

use std::sync::Mutex;

use laravel::Application;
use laravel::db::{self, col};
use laravel::model::{create, update};
use laravel::numeric::Decimal;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use rusty_register::http::auth;
use rusty_register::models::cart_rule::CartRule;
use rusty_register::models::core::{Channel, Currency};
use rusty_register::models::product::Product;
use rusty_register::models::sales::{Invoice, Order, OrderTransaction};
use rusty_register::models::tax::{TaxCategory, TaxMap, TaxRate};
use rusty_register::models::user::Admin;
use rusty_register::support::routes;
use rusty_register_stripe::StripeServiceProvider;
use rusty_register_stripe::client::sign;
use rusty_register_stripe::models::{StripeCheckoutSession, StripePayment};
use serde_json::{Value, json};

use crate::mock::{STRIPE, TEST_KEY, WEBHOOK_SECRET};

/// The settings of a storefront paying through the local Stripe, with `envs` over them.
pub fn stripe_envs(envs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = vec![
        ("STRIPE_ENABLED".into(), "true".into()),
        ("STRIPE_SECRET_KEY".into(), TEST_KEY.into()),
        ("STRIPE_WEBHOOK_SECRET".into(), WEBHOOK_SECRET.into()),
        ("STRIPE_API_URL".into(), STRIPE.url.clone()),
    ];

    for (name, value) in envs {
        all.retain(|(existing, _)| existing != name);
        all.push(((*name).into(), (*value).into()));
    }

    all
}

fn storefront(envs: &[(&str, &str)]) -> Application {
    rusty_register::testing::configure()
        .with_providers(|providers| {
            providers.add(StripeServiceProvider);
        })
        .with_envs(stripe_envs(envs))
        .create()
}

/// Switched on, with keys.
pub fn enabled() -> Application {
    storefront(&[])
}

/// Installed, not switched on.
pub fn disabled() -> Application {
    storefront(&[("STRIPE_ENABLED", "false")])
}

/// Installed with no `STRIPE_*` settings at all.
pub fn unconfigured() -> Application {
    rusty_register::testing::configure()
        .with_providers(|providers| {
            providers.add(StripeServiceProvider);
        })
        .with_envs([("STRIPE_API_URL", STRIPE.url.as_str())])
        .create()
}

/// Switched on without a secret key.
pub fn without_key() -> Application {
    storefront(&[("STRIPE_SECRET_KEY", "")])
}

/// Switched on with a publishable key where the secret key belongs.
pub fn with_publishable_key() -> Application {
    storefront(&[("STRIPE_SECRET_KEY", "pk_test_mock_plugin_suite_000000")])
}

/// Switched on with the keys only in the admin panel, as the built-in method kept them.
pub fn with_saved_keys() -> Application {
    storefront(&[("STRIPE_SECRET_KEY", ""), ("STRIPE_WEBHOOK_SECRET", "")])
}

/// The channel sells in the currency only.
pub async fn sell_in(code: &str) -> laravel::Result<()> {
    let currency = match Currency::query().filter(Currency::code.eq(code)).first().await? {
        Some(currency) => currency,
        None => {
            create!(Currency {
                code: code.to_owned(),
                name: code.to_owned(),
                symbol: Some(code.to_owned()),
                currency_position: None,
            })
            .await?
        }
    };

    let channel = Channel::query()
        .filter(Channel::code.eq("default"))
        .first()
        .await?
        .expect("the default channel");
    let channel_id = channel.id;
    let mut channel = channel;
    update!(channel {
        base_currency_id: currency.id
    })
    .await?;

    db::table("channel_currencies")
        .filter(col("channel_id").eq(channel_id))
        .delete()
        .await?;
    db::table("channel_currencies")
        .insert(
            db::Values::new()
                .set("channel_id", channel_id)
                .set("currency_id", currency.id),
        )
        .await?;

    Ok(())
}

/// A saved admin setting of the default channel, as the admin panel saves it.
pub async fn set_config(code: &str, value: &str) -> laravel::Result<()> {
    db::table("core_config").filter(col("code").eq(code)).delete().await?;
    db::table("core_config")
        .insert(
            db::Values::new()
                .set("code", code)
                .set("value", value)
                .set("channel_code", "default")
                .set("locale_code", "en"),
        )
        .await?;

    rusty_register::support::core::refresh().await?;

    Ok(())
}

/// An admin setting of the payment method, `sales.payment_methods.stripe.{field}`.
pub async fn save_setting(field: &str, value: &str) -> laravel::Result<()> {
    set_config(&format!("sales.payment_methods.stripe.{field}"), value).await
}

/// A tax category charging `rate` percent from the shipping origin, as the admin sets it up.
pub async fn tax_category(rate: u32) -> laravel::Result<u32> {
    for (code, value) in [
        ("sales.taxes.calculation.based_on", "shipping_origin"),
        ("sales.shipping.origin.country", "US"),
        ("sales.shipping.origin.state", ""),
        ("sales.shipping.origin.zipcode", "12345"),
    ] {
        set_config(code, value).await?;
    }

    let tax_rate = create!(TaxRate::factory() {
        country: "US",
        state: "",
        zip_code: "*",
        tax_rate: Decimal::from(rate),
    })
    .await?;
    let category = TaxCategory::factory().create().await?;
    create!(TaxMap::factory() {
        tax_category_id: category.id,
        tax_rate_id: tax_rate.id,
    })
    .await?;

    Ok(category.id)
}

/// A cart rule taking `amount` off every guest's cart in the default channel.
pub async fn cart_rule(amount: u32) -> laravel::Result<()> {
    let rule = create!(CartRule {
        name: format!("stripe-test-rule-{}", laravel::str::uuid().simple()),
        description: "Stripe test discount",
        coupon_type: 0,
        use_auto_generation: false,
        usage_per_customer: 100,
        uses_per_coupon: 100,
        times_used: 0u32,
        condition_type: 2i8,
        action_type: "by_fixed",
        discount_amount: Decimal::from(amount),
        end_other_rules: false,
        uses_attribute_conditions: false,
        discount_quantity: 0,
        discount_step: "0",
        apply_to_shipping: false,
        free_shipping: false,
        sort_order: 0u32,
        status: true,
    })
    .await?;

    let channel = Channel::query()
        .filter(Channel::code.eq("default"))
        .first()
        .await?
        .expect("the default channel");

    for group in [1_u32, 2, 3] {
        db::table("cart_rule_customer_groups")
            .insert(
                db::Values::new()
                    .set("cart_rule_id", rule.id)
                    .set("customer_group_id", group),
            )
            .await?;
    }
    db::table("cart_rule_channels")
        .insert(
            db::Values::new()
                .set("cart_rule_id", rule.id)
                .set("channel_id", channel.id),
        )
        .await?;

    Ok(())
}

/// A simple product, priced in the channel's currency, created and filled in by an admin through
/// the catalog's endpoints, with stock in the default inventory source.
pub async fn product(app: &Application, price: &str) -> laravel::Result<Product> {
    product_with(app, price, json!({})).await
}

/// A product as `product`, with more of the catalog form's fields filled in.
pub async fn product_with(app: &Application, price: &str, fields: Value) -> laravel::Result<Product> {
    let admin = Admin::factory().create().await?;
    let session = json!({ auth::admin::SESSION_KEY: admin.id });
    let sku = format!("stripe-test-{}", laravel::str::uuid().simple());

    app.post(routes::url("admin.catalog.products.store", vec![])?)
        .with_session(session.clone())
        .header("accept", "application/json")
        .json(json!({ "type": "simple", "attribute_family_id": 1, "sku": sku }))
        .await
        .assert_successful();

    let product = Product::query()
        .filter(Product::sku.eq(sku.as_str()))
        .first()
        .await?
        .expect("the product is created");

    let mut form = json!({
            "sku": sku,
            "url_key": sku,
            "name": "Stripe test product",
            "short_description": "A product for Stripe tests.",
            "description": "A product for Stripe tests.",
            "price": price,
            "weight": 1,
            "channel": "default",
            "locale": "en",
            "status": 1,
            "visible_individually": 1,
            "new": 0,
            "featured": 0,
            "guest_checkout": 1,
            "inventories": { "1": 100 },
    });
    for (key, value) in fields.as_object().into_iter().flatten() {
        form[key] = value.clone();
    }

    app.put(routes::url("admin.catalog.products.update", vec![product.id.into()])?)
        .with_session(session)
        .json(form)
        .await
        .assert_redirect();

    Ok(product)
}

/// A guest shopping in one browser session.
pub struct Shopper<'a> {
    app: &'a Application,
    session: Mutex<Option<String>>,
}

impl<'a> Shopper<'a> {
    pub fn new(app: &'a Application) -> Self {
        Self {
            app,
            session: Mutex::new(None),
        }
    }

    fn cookie_name(&self) -> String {
        self.app.config().session.cookie.clone()
    }

    fn keep(&self, response: TestResponse) -> TestResponse {
        if let Some(session) = response.cookie(&self.cookie_name()) {
            *self.session.lock().unwrap() = Some(session);
        }
        response
    }

    fn with_session(&self, request: laravel::testing::TestRequest) -> laravel::testing::TestRequest {
        match self.session.lock().unwrap().clone() {
            Some(session) => request.cookie(&self.cookie_name(), session),
            None => request,
        }
    }

    pub async fn get(&self, url: &str) -> TestResponse {
        let request = self.with_session(self.app.get(url));
        self.keep(request.await)
    }

    pub async fn post_json(&self, url: &str, body: Value) -> TestResponse {
        let request = self.with_session(self.app.post(url).header("accept", "application/json").json(body));
        self.keep(request.await)
    }

    /// The product in the cart (or bought now), the address and the shipping method; returns the
    /// payment methods checkout lists and the buy now token, if any.
    pub async fn prepare_with(
        &self,
        product: &Product,
        shipping: &str,
        buy_now: bool,
    ) -> laravel::Result<(Vec<String>, Option<String>)> {
        let added = self
            .post_json(
                &routes::url("shop.api.checkout.cart.store", vec![])?,
                json!({ "product_id": product.id, "quantity": 1, "is_buy_now": i32::from(buy_now) }),
            )
            .await;
        added.assert_ok();

        let token = buy_now.then(|| {
            let redirect = added.json()["redirect"].as_str().unwrap_or_default().to_owned();
            let (_, token) = redirect.split_once("buy_now=").expect("buy now gives a token");
            routes::urldecode(token.split('&').next().unwrap_or_default())
        });

        let address = json!({
            "first_name": "Jan",
            "last_name": "Testowy",
            "email": "shopper@example.test",
            "address": ["Test Street 1"],
            "city": "Warszawa",
            "postcode": "00-001",
            "phone": "500600700",
            "country": "PL",
            "state": "MZ",
        });
        let mut billing = address.clone();
        billing["use_for_shipping"] = json!(true);

        self.post_json(
            &routes::url("shop.checkout.onepage.addresses.store", vec![])?,
            with_token(json!({ "billing": billing, "shipping": address }), token.as_deref()),
        )
        .await
        .assert_ok();

        let methods = self
            .post_json(
                &routes::url("shop.checkout.onepage.shipping_methods.store", vec![])?,
                with_token(json!({ "shipping_method": shipping }), token.as_deref()),
            )
            .await;
        methods.assert_ok();

        let listed = methods.json()["payment_methods"]
            .as_array()
            .map(|methods| {
                methods
                    .iter()
                    .filter_map(|method| method["method"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        Ok((listed, token))
    }

    /// The cart up to the payment step, with free shipping; the methods checkout lists.
    pub async fn prepare(&self, product: &Product) -> laravel::Result<Vec<String>> {
        Ok(self.prepare_with(product, "free_free", false).await?.0)
    }

    pub async fn choose(&self, method: &str, token: Option<&str>) -> TestResponse {
        let url = routes::url("shop.checkout.onepage.payment_methods.store", vec![]).unwrap();
        self.post_json(&url, with_token(json!({ "payment": { "method": method } }), token))
            .await
    }

    /// Submits the order, as the checkout's last step does.
    pub async fn submit_order(&self, token: Option<&str>) -> TestResponse {
        let url = routes::url("shop.checkout.onepage.orders.store", vec![]).unwrap();
        self.post_json(&url, with_token(json!({}), token)).await
    }

    /// Places the order; returns where checkout sends the shopper.
    pub async fn place_order(&self, token: Option<&str>) -> laravel::Result<String> {
        let response = self.submit_order(token).await;
        response.assert_ok();

        Ok(response.json()["data"]["redirect_url"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }
}

/// Each of `methods` is refused as the cart's payment, and the order submitted without one is not
/// placed: no order, no Stripe payment.
pub async fn refused_without_an_order(shopper: &Shopper<'_>, methods: &[&str]) -> laravel::Result<()> {
    let orders = Order::query().count().await?;
    let payments = StripePayment::query().count().await?;

    for method in methods {
        shopper.choose(method, None).await.assert_status(403);
    }

    let response = shopper.submit_order(None).await;
    response.assert_status(500);
    assert!(
        !response.json()["message"].as_str().unwrap_or_default().is_empty(),
        "checkout says why: {}",
        response.text()
    );
    assert_eq!(Order::query().count().await?, orders, "no order is placed");
    assert_eq!(StripePayment::query().count().await?, payments, "no payment is opened");

    Ok(())
}

fn with_token(mut body: Value, token: Option<&str>) -> Value {
    if let Some(token) = token {
        body["buy_now"] = json!(token);
    }
    body
}

/// The path and query of a URL, which the test client requests.
pub fn local(url: &str) -> String {
    match url.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/".to_owned(), |index| rest[index..].to_owned()),
        None => url.to_owned(),
    }
}

/// The payment the pay page's link names.
pub async fn payment_of(page_url: &str) -> laravel::Result<(Order, StripePayment)> {
    let path = local(page_url);
    let reference = path
        .trim_start_matches("/stripe/pay/")
        .split('?')
        .next()
        .unwrap_or_default()
        .to_owned();
    let payment = StripePayment::query()
        .filter(StripePayment::reference.eq(reference.as_str()))
        .first()
        .await?
        .expect("checkout opened a Stripe payment");
    let order = Order::find_or_fail(u32::try_from(payment.order_id).unwrap()).await?;

    Ok((order, payment))
}

/// A guest's order placed with Stripe: the shopper, the payment page, the order and its payment.
pub async fn order_with<'a>(
    app: &'a Application,
    product: &Product,
) -> laravel::Result<(Shopper<'a>, String, Order, StripePayment)> {
    let shopper = Shopper::new(app);
    let listed = shopper.prepare(product).await?;
    assert!(listed.contains(&"stripe".to_owned()), "{listed:?}");
    shopper.choose("stripe", None).await.assert_ok();
    let page = local(&shopper.place_order(None).await?);
    let (order, payment) = payment_of(&page).await?;

    Ok((shopper, page, order, payment))
}

/// The Stripe session the pay page sent the shopper to.
pub fn session_of(response: &TestResponse) -> String {
    response
        .header("location")
        .unwrap_or_default()
        .trim_start_matches(crate::mock::CHECKOUT)
        .to_owned()
}

pub async fn sessions_of(payment: &StripePayment) -> laravel::Result<Vec<StripeCheckoutSession>> {
    StripeCheckoutSession::query()
        .filter(StripeCheckoutSession::payment_id.eq(payment.id))
        .order_by(StripeCheckoutSession::number)
        .get()
        .await
}

pub async fn transactions_of(order: &Order) -> laravel::Result<Vec<OrderTransaction>> {
    OrderTransaction::query()
        .filter(OrderTransaction::order_id.eq(order.id))
        .get()
        .await
}

pub async fn invoices_of(order: &Order) -> laravel::Result<Vec<Invoice>> {
    Invoice::query().filter(Invoice::order_id.eq(order.id)).get().await
}

/// An event Stripe signed with `secret`, delivered to the webhook.
pub async fn deliver(app: &Application, r#type: &str, object: Value, secret: &str) -> TestResponse {
    deliver_event(app, event(r#type, object), secret).await
}

pub fn event(r#type: &str, object: Value) -> Value {
    json!({
        "id": format!("evt_mock_{}", laravel::str::uuid().simple()),
        "object": "event",
        "type": r#type,
        "livemode": object["livemode"].as_bool().unwrap_or(false),
        "data": { "object": object },
    })
}

pub async fn deliver_event(app: &Application, event: Value, secret: &str) -> TestResponse {
    let payload = event.to_string();
    let now = laravel::now().timestamp().as_second();

    app.post("/stripe/webhook")
        .header("content-type", "application/json")
        .header("stripe-signature", sign(payload.as_bytes(), secret, now))
        .body(payload)
        .await
}

/// The order is paid once, by the payment intent: an invoice, one transaction, `processing`.
pub async fn settled(order: &Order, payment: &StripePayment, intent: &str) -> laravel::Result<()> {
    let order = Order::find_or_fail(order.id).await?;
    let payment = StripePayment::find_or_fail(payment.id).await?;
    let transactions = transactions_of(&order).await?;

    assert!(payment.is_paid(), "the payment is paid");
    assert_eq!(payment.payment_intent.as_deref(), Some(intent));
    assert_eq!(order.status.as_deref(), Some(Order::STATUS_PROCESSING));
    assert_eq!(transactions.len(), 1, "one transaction");
    assert_eq!(transactions[0].transaction_id, intent);
    assert_eq!(transactions[0].payment_method.as_deref(), Some("stripe"));
    assert_eq!(transactions[0].amount, order.base_grand_total);
    assert_ne!(transactions[0].invoice_id, 0, "the order is invoiced");
    assert_eq!(invoices_of(&order).await?.len(), 1, "one invoice");

    Ok(())
}

/// Nothing was settled for the order.
pub async fn unpaid(order: &Order, payment: &StripePayment) -> laravel::Result<()> {
    let order = Order::find_or_fail(order.id).await?;
    let payment = StripePayment::find_or_fail(payment.id).await?;

    assert!(!payment.is_paid(), "the payment is not paid");
    assert_eq!(order.status.as_deref(), Some(Order::STATUS_PENDING_PAYMENT));
    assert!(transactions_of(&order).await?.is_empty(), "no transaction");
    assert!(invoices_of(&order).await?.is_empty(), "no invoice");

    Ok(())
}

/// The money evidence of a scenario, printed for the report.
pub async fn evidence(scenario: &str, order: &Order, payment: &StripePayment) -> laravel::Result<()> {
    let order = Order::find_or_fail(order.id).await?;
    let payment = StripePayment::find_or_fail(payment.id).await?;
    let transactions = transactions_of(&order).await?;
    let invoices = invoices_of(&order).await?.len();

    println!(
        "EVIDENCE scenario={scenario} order=#{} order_id={} amount={} {} grand_total={} payment_state={} payment_intent={} transactions={:?} invoices={} order_status={}",
        order.increment_id,
        order.id,
        payment.amount,
        payment.currency,
        order.grand_total.map(|total| total.to_string()).unwrap_or_default(),
        payment.state,
        payment.payment_intent.unwrap_or_default(),
        transactions
            .iter()
            .map(|transaction| transaction.transaction_id.clone())
            .collect::<Vec<_>>(),
        invoices,
        order.status.unwrap_or_default(),
    );

    Ok(())
}
