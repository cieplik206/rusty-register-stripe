# rusty-register-stripe

Stripe Checkout payments for [Rusty Register](https://github.com/cieplik206/rusty-register) shops on Laravel for Rust and PostgreSQL.

The plugin replaces the storefront's built-in Stripe method. It keeps the method code `stripe`, the admin panel's settings, the translations, the logo and the `/stripe/...` URLs, so existing orders, saved settings and webhook endpoints keep working. It brings its own migrations, configuration, routes, views, assets and tests. It is **off by default**.

## How it pays

1. Checkout places the order once (the core's `place_order_for_gateway`) and asks the plugin where to send the shopper. Inside the core's transaction the plugin only records a payment for the order and returns a stable local URL, `/stripe/pay/{reference}`. No request goes to Stripe there.
2. The payment page opens a Stripe Checkout Session for the order, outside any transaction, and sends the shopper to it (`303`). Visiting the page again, in another tab or after a failure, leads to the same open session.
3. Stripe confirms the payment through the signed webhook, and the shopper comes back to `/stripe/success`. Either one books the payment, but only after reading the session again from Stripe's API and checking its status, mode, reference, order, amount and currency, and those of its payment intent. The return alone never confirms a payment.
4. Booking happens once, under row locks on the payment, the session and the order: the order is invoiced, one `order_transactions` row is recorded (`transaction_id` = the payment intent, `payment_method` = `stripe`), the order moves to `processing`, and a comment is added.

The amount sent to Stripe is the order's grand total, in the order's currency, in Stripe's smallest unit:

- items as lines (a row whose unit price isn't a whole number of minor units becomes one line `name × qty`; more than 96 rows are folded into one line), then shipping and tax as their own lines;
- the discount as a one-time Stripe coupon for its exact amount (`duration=once`, `max_redemptions=1`);
- a rounding difference between the lines and the grand total as a last line or as part of the coupon, so Stripe always charges exactly the order's grand total;
- zero-decimal currencies (`JPY`, `KRW`, ...) in whole units, three-decimal currencies (`BHD`, `JOD`, `KWD`, `OMR`, `TND`) in thousandths rounded to tens. `ISK` and `UGX` (special-cased by Stripe), and currencies Stripe doesn't charge in, are not offered.

Stripe is listed at checkout only when all of these hold: `STRIPE_ENABLED=true`, a usable secret key is configured, the channel hasn't switched the method off in the admin panel, the cart's currency is one Stripe charges in, and the total is between Stripe's minimum for the currency and its maximum (99,999,999 minor units).

## Installing

1. Add the crate next to the core:

   ```toml
   [dependencies]
   rusty-register = { git = "https://github.com/cieplik206/rusty-register.git", branch = "main" }
   rusty-register-stripe = { git = "https://github.com/cieplik206/rusty-register-stripe.git", branch = "main" }
   ```

   Run `cargo generate-lockfile` for a new app or `cargo check` to update an existing lockfile.

2. Register the provider after the core's in `src/app.rs`:

   ```rust
   .with_providers(|providers| {
       providers.add(rusty_register::RustyRegisterServiceProvider);
       providers.add(rusty_register_stripe::StripeServiceProvider);
   })
   ```

3. Migrate. This creates `stripe_payments`, `stripe_checkout_sessions` and `stripe_events`; it changes no table of the core:

   ```bash
   cargo run --locked -- migrate
   ```

4. Configure the plugin from [`examples/stripe.env.example`](examples/stripe.env.example). Every value there is a placeholder. Keep real keys in the shop's environment, never in Git.

5. In the Stripe Dashboard, add the webhook endpoint `https://<shop>/stripe/webhook` with the events listed in the example file, and put its signing secret in `STRIPE_WEBHOOK_SECRET`.

6. Switch it on with `STRIPE_ENABLED=true`.

`tools/install-check.sh` repeats steps 1–3 in an empty directory outside this repository, with a minimal host (`host/`: the core and this plugin only). It publishes the core's views, migrates and seeds an empty database, and runs the host's tests, which check that checkout leaves Stripe out until it is switched on and that a simple product can be bought through the storefront and a local Stripe double:

```bash
DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/stripe_host \
TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/stripe_host_testing \
PLUGIN_GIT=https://github.com/cieplik206/rusty-register-stripe.git PLUGIN_REV=$(git rev-parse HEAD) \
tools/install-check.sh
```

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `STRIPE_ENABLED` | `false` | Offer Stripe at checkout at all. |
| `STRIPE_SECRET_KEY` | — | `sk_test_…`/`rk_test_…` (test mode) or `sk_live_…`/`rk_live_…` (live mode). Publishable keys and placeholders are refused. |
| `STRIPE_WEBHOOK_SECRET` | — | The endpoint's signing secret (`whsec_…`). Without it every webhook is refused. |
| `STRIPE_PAYMENT_METHOD_TYPES` | `card` | Comma-separated `payment_method_types`; empty lets Stripe choose from the Dashboard's settings. |
| `STRIPE_WEBHOOK_TOLERANCE` | `300` | How old, in seconds, a signed webhook may be (1–3600). |
| `STRIPE_API_URL` | — | Only for a local test double. |

The plugin declares the method's section of the admin panel itself (`Configuration > Sales > Payment Methods > Stripe`), added to the core's `config('core')` at boot: once, in place of a section the core may still declare under the same key, after the other payment methods, leaving every other section as it is. It keeps the built-in method's codes, scopes and rules, so the settings shops saved stay where they are:

| Code `sales.payment_methods.stripe.…` | Scope | Rule | Used for |
|---|---|---|---|
| `active` | channel | boolean | Off hides the method from checkout for the channel; an order already waiting for its payment can still be paid. Default on. |
| `title`, `description` | channel and locale | `title`: `required_if:active,1` | What checkout shows; the plugin's translation by default. |
| `image` | channel | `mimes:bmp,jpeg,jpg,png,webp` | The logo; the plugin's by default. |
| `sandbox` | channel | boolean | Which saved keys are used while `STRIPE_SECRET_KEY` is unset. |
| `sort` | channel | `required_if:active,1\|integer\|min:1` | Sort order. Default 1. |

Every field but `active` shows only while `active` is on (`depends: active:1`). Labels are the core's shared payment-method labels, shown in the admin's locale; the section's own name and note come from the core's labels while it has them, otherwise from the plugin's translations in the application's locale.

**The keys are not in the form.** The core's configuration page sends every stored value to the browser, `password` fields included, so a key in the form could be read by anyone who opens the page. Keys come from the environment, which always wins. Keys the built-in method saved (`api_key`/`api_test_key`, `webhook_secret`/`webhook_test_secret`, read from the default channel by `sandbox`) keep working while `STRIPE_SECRET_KEY` or `STRIPE_WEBHOOK_SECRET` is unset, and are never shown. The placeholder keys Bagisto ships (`API_TEST_KEY`, ...) are never used. `STRIPE_ENABLED` is the master switch: the panel's `active` can only switch the method off for a channel.

## Upgrading from the built-in method

- **Orders** keep `payment_method = stripe`. Their transactions, refunds and admin views don't change.
- **Payments already in flight** — Checkout Sessions the built-in method opened for a cart (metadata `cart_id`, no order yet) — still complete: the shopper's return to `/stripe/success?session_id=…` and the webhook place the cart's order once, after Stripe's API confirms the session paid exactly the cart's total.
- **Refunds and disputes** made in the Stripe Dashboard are recorded for orders of both the built-in method and the plugin.
- **The webhook URL** stays `/stripe/webhook`; subscribe the additional events from the example file.
- **The Cashier page** `/stripe/payment/{id}` is kept: it leads to the plugin's payment page for a payment intent it knows and answers `404` otherwise, without calling Stripe; a `redirect` to another host is refused with `403`, as Cashier's `VerifyRedirectUrl` does.

## Routes

| Route | What it does |
|---|---|
| `GET /stripe/pay/{reference}` | The payment page: on to the open Checkout Session (opened first if needed), or a status page (processing, waiting, failed, unavailable). Throttled to 20 a minute. |
| `GET /stripe/success` | The return from Checkout. Verifies the session with Stripe's API; settles nothing by itself. |
| `GET /stripe/cancel` | The shopper left Checkout: the order keeps waiting and can be paid from the page shown. |
| `GET /stripe/redirect` | The built-in method's redirect route: back to checkout. |
| `POST /stripe/webhook` | Stripe's signed events. The **only** route without CSRF protection. |
| `GET /stripe/payment/{id}` | Laravel Cashier's payment route, kept for old links. |

The `reference` is `{order id}-{uuid}`, so it can't be guessed.

## How a payment is kept

There are three separate states:

- **The order's status** (the core's): `pending_payment` while the shopper pays, `processing` once paid.
- **The payment's state**: `awaiting` or `paid`, one payment per order (unique `order_id`), the amount in minor units (`bigint`), the currency and the key's mode (`test`/`live`).
- **Each Checkout Session**: the plugin's `sending`, `uncertain` or `failed` while a request is out or was refused, then Stripe's `open`, `complete` or `expired`.

Retries and races:

- Each session request has its own `Idempotency-Key`. A lost or ambiguous answer (timeout, connection error, 5xx, 409, 429) sends *the same request* again under the same key, so Stripe never opens a second session for it. A refused request (4xx) lets the shopper start a new one. An expired or failed session is replaced by a new one, with a new key.
- Concurrent visits of the payment page are serialized on the payment's row lock and lead to one session.
- Every webhook event is kept by its id (`stripe_events`): a redelivery is answered `duplicate` without being handled again. Settling is idempotent anyway, so concurrent deliveries and the shopper's return book the order once.
- A second paid session of a paid order, or a payment of a canceled order, is not booked again: it is commented on the order, for a refund in the Dashboard.
- A session that doesn't match its payment (another amount, currency, mode, reference or order) is never booked; the reason is commented on the order.

Webhooks:

- the `Stripe-Signature` header is checked (HMAC-SHA256 of `t.payload`, every `v1` signature, constant-time, within the tolerance); otherwise `400`;
- events of the other mode, or carrying a connected account, are ignored (`200`);
- the session or charge an event names is always read again from Stripe's API; the event's own copy is never trusted;
- a failure that Stripe should retry (Stripe or the database unreachable) is answered `500`; everything else `200` with the outcome, e.g. `{"status":"order_paid"}`.

Handled events: `checkout.session.completed`, `checkout.session.async_payment_succeeded`, `checkout.session.async_payment_failed`, `checkout.session.expired`, `charge.refunded` (recorded as a full refund of the order or an adjustment refund, converted to the base currency in proportion to the charge), `charge.dispute.created` and `charge.dispute.closed` (comments).

### What is never stored or logged

- Card data never reaches the shop: the shopper pays on Stripe's page.
- Keys are never logged; `SecretKey`'s `Debug` redacts them.
- Logs carry the order id, the payment and session ids, Stripe's ids and statuses.

## Stripe API

- `POST /v1/checkout/sessions` (`mode=payment`, `line_items[][price_data]`, `discounts`, `client_reference_id`, `metadata`, `payment_intent_data`, `success_url` with `{CHECKOUT_SESSION_ID}`, `cancel_url`, `customer_email`, `locale=auto`, `payment_method_types`), `POST /v1/coupons`, `GET /v1/checkout/sessions/{id}?expand[]=payment_intent`, `GET /v1/checkout/sessions?payment_intent=…` and `GET /v1/charges/{id}`.
- Requests are form-encoded, authenticated with the secret key, pinned to `Stripe-Version: 2025-08-27.basil`, with a 30-second timeout for writes and 20 seconds for reads.

## Tests

```bash
TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/stripe_testing cargo test --locked
```

Every integration test runs the real provider in a storefront of the core on PostgreSQL. Stripe is played by a local HTTP server (`tests/stripe/mock.rs`), so no request leaves the machine. The double checks the key and the pinned API version, decodes Stripe's form encoding, replays answers per idempotency key (and refuses a key reused with other parameters), totals each session from its lines and coupon, and lets a test pay, delay, fail, expire, refund or change a session, refuse a request or lose its answer.

| Module | Covers |
|---|---|
| `checkout` | An order paid through checkout and the webhook; lines, discount (cart rule), shipping and tax as Stripe receives them; a zero-decimal currency; buy now. |
| `returns` | The return paying only after Stripe confirms; a return before payment, with another order's session or a made-up one; cancel. |
| `webhooks` | Bad, old, missing and tampered signatures; other mode or account; forged event copies; amount, currency, order and payment intent mismatches; delayed, failed and expired payments; a second paid session. |
| `retries` | The same page for the same order; concurrent visits; a lost answer and a 5xx resent under the same key; a refused request; concurrent deliveries with the return. |
| `refunds` | Partial and full refunds once each; refunds of unknown charges; disputes. |
| `legacy` | Sessions of the built-in method: return, webhook, refund, and a cart that changed. |
| `availability` | Off by default, switched off, missing or publishable key, channel switch, minimum amount, unsupported currencies, listing, admin settings and saved keys, a canceled order. |
| `admin` | The section in `config('core')` once, the configuration page without keys, saving per channel and locale, validation as for the core's methods, the environment over saved keys. |
| `pages` | The Cashier route, `/stripe/redirect`, unknown payments, CSRF, live mode. |

The plugin needs a core whose built-in Stripe method has been removed: a core that still registers its own `/stripe/...` routes refuses to start with the plugin installed, naming every route registered twice. The integration tests run against such a core.

Lines starting with `EVIDENCE` (shown with `-- --nocapture`) print, for each money scenario, the order, the amount, the payment's state, the payment intent, the transaction ids, the invoices and the final order status.

CI runs `cargo fmt --check`, Clippy, the tests against a PostgreSQL service and `cargo package --list`, then `tools/install-check.sh` with the plugin pinned to the commit under test. No secrets are needed.

## License

MIT, see `LICENSE`. See `NOTICE.md` for the Bagisto, Laravel Cashier and Stripe notices.
