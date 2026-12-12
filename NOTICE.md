# Notices

rusty-register-stripe is a plugin for [Rusty Register](https://github.com/cieplik206/rusty-register), an independent Rust port of [Bagisto](https://bagisto.com). It is not affiliated with or endorsed by Webkul Software, Laravel Holdings Inc. or Stripe, Inc.

## Bagisto

The translations under `resources/lang` (the strings of Bagisto's Stripe payment package, kept so the built-in method's wording, admin titles and messages stay the same, and the Stripe section's name and description from Bagisto's admin translations) and the logo `public/images/stripe.png` come from Rusty Register, which derives them from Bagisto 2.5.1, © 2010–2025 Webkul Software, MIT licensed. See `LICENSE-BAGISTO.md`. The plugin's own strings added to `en.json` and `pl.json` (among them `admin.section-info` and `admin.sandbox-info`) are covered by `LICENSE`.

## Laravel Cashier

`GET /stripe/payment/{id}` keeps the route that Bagisto's `laravel/cashier` dependency registers (`cashier.payment`), and its redirect check follows Cashier's `VerifyRedirectUrl` middleware. Laravel Cashier is © Taylor Otwell, MIT licensed:

> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## Stripe

"Stripe" and the Stripe logo are trademarks of Stripe, Inc. The logo is shown only to name the payment method at checkout. The plugin talks to Stripe's public HTTP API; it does not include Stripe's SDKs.
