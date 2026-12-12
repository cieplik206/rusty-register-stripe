//! Amounts as Stripe counts them: integers in the currency's smallest unit, with Stripe's own
//! exponent for each currency rather than the decimals a shop configured for it.
//!
//! - Zero-decimal currencies (`JPY`, `KRW`, ...) are sent in whole units.
//! - Three-decimal currencies (`BHD`, `JOD`, `KWD`, `OMR`, `TND`) are sent in thousandths that
//!   must end in `0`, so they are rounded to the nearest ten.
//! - `ISK` and `UGX`, which Stripe sends as two-decimal amounts of whole units for backwards
//!   compatibility, are not offered: the plugin fails closed on them.
//! - Every other currency Stripe presents charges in is a two-decimal currency; a code Stripe does
//!   not charge in is not offered at all.

use laravel::numeric::Decimal;

/// Stripe's zero-decimal currencies.
const ZERO_DECIMAL: [&str; 15] = [
    "BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA", "PYG", "RWF", "VND", "VUV", "XAF", "XOF", "XPF",
];

/// Stripe's three-decimal currencies, whose amounts must be divisible by 10.
const THREE_DECIMAL: [&str; 5] = ["BHD", "JOD", "KWD", "OMR", "TND"];

/// Currencies Stripe writes in a backwards-compatible form the plugin does not risk.
const NOT_OFFERED: [&str; 2] = ["ISK", "UGX"];

/// The currencies Stripe Checkout charges cards in (Stripe's list of supported presentment
/// currencies). A shop selling in another currency is not offered Stripe.
const SUPPORTED: [&str; 139] = [
    "AED", "AFN", "ALL", "AMD", "ANG", "AOA", "ARS", "AUD", "AWG", "AZN", "BAM", "BBD", "BDT", "BGN", "BHD", "BIF",
    "BMD", "BND", "BOB", "BRL", "BSD", "BWP", "BYN", "BZD", "CAD", "CDF", "CHF", "CLP", "CNY", "COP", "CRC", "CVE",
    "CZK", "DJF", "DKK", "DOP", "DZD", "EGP", "ETB", "EUR", "FJD", "FKP", "GBP", "GEL", "GIP", "GMD", "GNF", "GTQ",
    "GYD", "HKD", "HNL", "HTG", "HUF", "IDR", "ILS", "INR", "ISK", "JMD", "JOD", "JPY", "KES", "KGS", "KHR", "KMF",
    "KRW", "KWD", "KYD", "KZT", "LAK", "LBP", "LKR", "LRD", "LSL", "MAD", "MDL", "MGA", "MKD", "MMK", "MNT", "MOP",
    "MUR", "MVR", "MWK", "MXN", "MYR", "MZN", "NAD", "NGN", "NIO", "NOK", "NPR", "NZD", "OMR", "PAB", "PEN", "PGK",
    "PHP", "PKR", "PLN", "PYG", "QAR", "RON", "RSD", "RUB", "RWF", "SAR", "SBD", "SCR", "SEK", "SGD", "SHP", "SLE",
    "SOS", "SRD", "STD", "SZL", "THB", "TJS", "TND", "TOP", "TRY", "TTD", "TWD", "TZS", "UAH", "UGX", "USD", "UYU",
    "UZS", "VND", "VUV", "WST", "XAF", "XCD", "XOF", "XPF", "YER", "ZAR", "ZMW",
];

/// The smallest charge Stripe accepts in a currency it settles in, in minor units.
const MINIMUMS: [(&str, i64); 24] = [
    ("AED", 200),
    ("AUD", 50),
    ("BGN", 100),
    ("BRL", 50),
    ("CAD", 50),
    ("CHF", 50),
    ("CZK", 1500),
    ("DKK", 250),
    ("EUR", 50),
    ("GBP", 30),
    ("HKD", 400),
    ("HUF", 17500),
    ("INR", 50),
    ("JPY", 50),
    ("MXN", 1000),
    ("MYR", 200),
    ("NOK", 300),
    ("NZD", 50),
    ("PLN", 200),
    ("RON", 200),
    ("SEK", 300),
    ("SGD", 50),
    ("THB", 1000),
    ("USD", 50),
];

/// The largest amount Stripe charges (eight digits of minor units).
pub const MAXIMUM: i64 = 99_999_999;

/// A currency Stripe charges in, by its upper-case ISO code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Currency {
    pub code: String,
    /// How many decimals Stripe's integer amounts carry.
    pub exponent: u32,
    /// The step every amount must be a multiple of (10 for three-decimal currencies).
    pub step: i64,
}

impl Currency {
    /// The currency of an ISO code in any case, `None` for a code Stripe's rules are not known
    /// for or that the plugin does not offer.
    pub fn of(code: &str) -> Option<Self> {
        let code = code.trim().to_ascii_uppercase();

        if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return None;
        }

        if !SUPPORTED.contains(&code.as_str()) || NOT_OFFERED.contains(&code.as_str()) {
            return None;
        }

        let (exponent, step) = if ZERO_DECIMAL.contains(&code.as_str()) {
            (0, 1)
        } else if THREE_DECIMAL.contains(&code.as_str()) {
            (3, 10)
        } else {
            (2, 1)
        };

        Some(Self { code, exponent, step })
    }

    /// The code as Stripe writes it in requests (`usd`).
    pub fn lower(&self) -> String {
        self.code.to_ascii_lowercase()
    }

    /// The smallest amount Stripe charges in the currency, in minor units.
    pub fn minimum(&self) -> i64 {
        MINIMUMS
            .iter()
            .find(|(code, _)| *code == self.code)
            .map_or(self.step, |(_, minimum)| *minimum)
    }

    /// Whether Stripe takes the amount in one charge.
    pub fn accepts(&self, amount: i64) -> bool {
        amount >= self.minimum() && amount <= MAXIMUM && amount % self.step == 0
    }

    /// A non-negative decimal amount in minor units, rounded half up to the currency's step.
    pub fn minor_units(&self, amount: &Decimal) -> Option<i64> {
        let units = to_minor(&amount.to_string(), self.exponent)?;

        Some(round_to_step(units, self.step))
    }

    /// `12.34 EUR`, for comments and pages.
    pub fn format(&self, amount: i64) -> String {
        let sign = if amount < 0 { "-" } else { "" };
        let amount = amount.unsigned_abs();

        if self.exponent == 0 {
            return format!("{sign}{amount} {}", self.code);
        }

        let scale = 10u64.pow(self.exponent);
        format!(
            "{sign}{}.{:0width$} {}",
            amount / scale,
            amount % scale,
            self.code,
            width = self.exponent as usize
        )
    }
}

/// A decimal written in text (`123.4567`) in units of `10^-exponent`, rounded half up on the next
/// digit. Negative amounts give `None`.
pub fn to_minor(text: &str, exponent: u32) -> Option<i64> {
    let text = text.trim();

    if text.starts_with('-') {
        return None;
    }

    let text = text.trim_start_matches('+');
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));

    if whole.is_empty() && fraction.is_empty() {
        return None;
    }

    let whole: i64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let digits: Vec<i64> = fraction
        .chars()
        .map(|digit| digit.to_digit(10).map(i64::from))
        .collect::<Option<_>>()?;

    let mut minor = whole.checked_mul(10i64.checked_pow(exponent)?)?;
    for position in 0..exponent as usize {
        let digit = digits.get(position).copied().unwrap_or(0);
        minor = minor.checked_add(digit * 10i64.pow(exponent - 1 - position as u32))?;
    }

    if digits.get(exponent as usize).copied().unwrap_or(0) >= 5 {
        minor = minor.checked_add(1)?;
    }

    Some(minor)
}

/// The amount rounded half up to a multiple of `step`.
pub fn round_to_step(amount: i64, step: i64) -> i64 {
    if step <= 1 {
        return amount;
    }

    (amount + step / 2) / step * step
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    #[test]
    fn uses_stripes_exponent_for_each_currency() {
        assert_eq!(Currency::of("usd").unwrap().exponent, 2);
        assert_eq!(Currency::of("PLN").unwrap().exponent, 2);
        assert_eq!(Currency::of("JPY").unwrap().exponent, 0);
        assert_eq!(Currency::of("KWD").unwrap().exponent, 3);
        assert!(Currency::of("ISK").is_none());
        assert!(Currency::of("UGX").is_none());
        assert!(Currency::of("US").is_none());
        assert!(Currency::of("U$D").is_none());
        assert!(Currency::of("XYZ").is_none(), "a code Stripe does not charge in");
        assert!(Currency::of("HRK").is_none(), "a withdrawn currency");
    }

    #[test]
    fn counts_minor_units_exactly_and_rounds_half_up() {
        let usd = Currency::of("USD").unwrap();
        assert_eq!(usd.minor_units(&decimal("123.45")), Some(12345));
        assert_eq!(usd.minor_units(&decimal("123.4500")), Some(12345));
        assert_eq!(usd.minor_units(&decimal("0.01")), Some(1));
        assert_eq!(usd.minor_units(&decimal("10")), Some(1000));
        assert_eq!(usd.minor_units(&decimal("19.9949")), Some(1999));
        assert_eq!(usd.minor_units(&decimal("19.9950")), Some(2000));
        assert_eq!(usd.minor_units(&decimal("-1.00")), None);

        let jpy = Currency::of("JPY").unwrap();
        assert_eq!(jpy.minor_units(&decimal("1500.00")), Some(1500));
        assert_eq!(jpy.minor_units(&decimal("1500.50")), Some(1501));

        let kwd = Currency::of("KWD").unwrap();
        assert_eq!(kwd.minor_units(&decimal("12.345")), Some(12350));
        assert_eq!(kwd.minor_units(&decimal("12.344")), Some(12340));
        assert_eq!(kwd.minor_units(&decimal("12.34")), Some(12340));
    }

    #[test]
    fn knows_the_limits_of_a_charge() {
        let usd = Currency::of("USD").unwrap();
        assert!(!usd.accepts(49));
        assert!(usd.accepts(50));
        assert!(usd.accepts(MAXIMUM));
        assert!(!usd.accepts(MAXIMUM + 1));
        assert!(!Currency::of("PLN").unwrap().accepts(199));
        assert!(!Currency::of("KWD").unwrap().accepts(1005));
        assert!(Currency::of("KWD").unwrap().accepts(1010));
        assert!(
            Currency::of("ZAR").unwrap().accepts(1),
            "no known minimum: Stripe decides"
        );
    }

    #[test]
    fn formats_minor_units() {
        assert_eq!(Currency::of("EUR").unwrap().format(1234), "12.34 EUR");
        assert_eq!(Currency::of("EUR").unwrap().format(5), "0.05 EUR");
        assert_eq!(Currency::of("JPY").unwrap().format(500), "500 JPY");
        assert_eq!(Currency::of("KWD").unwrap().format(12340), "12.340 KWD");
    }
}
