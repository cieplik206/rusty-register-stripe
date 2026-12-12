//! The `STRIPE_*` settings, and the storefront's earlier Stripe settings
//! (`sales.payment_methods.stripe.*`) the plugin still reads.
//!
//! The plugin stays out of checkout until `STRIPE_ENABLED` is on and a secret key is set. The
//! secret key and the webhook signing secret come from the environment; for a shop upgrading from
//! the storefront's built-in Stripe method, the keys it saved in the admin panel are read as a
//! fallback, from the default channel, so one set of keys serves checkout, returns and webhooks.

use laravel::config::Section;
use rusty_register::support::core;
use serde_json::Value;

/// The method's code, kept from the storefront's built-in method so existing orders, carts and
/// settings still name it.
pub const CODE: &str = "stripe";

/// The API version every request pins, so Stripe's answers keep the shape the plugin reads.
pub const API_VERSION: &str = "2025-08-27.basil";

/// Stripe's API, the switch and the keys.
#[derive(Clone, Section)]
pub struct StripeConfig {
    /// Offer Stripe at checkout at all.
    #[env("STRIPE_ENABLED", default = false)]
    pub enabled: bool,
    /// The secret (`sk_…`) or restricted (`rk_…`) key. Its prefix sets test or live mode.
    #[env("STRIPE_SECRET_KEY")]
    pub secret_key: Option<String>,
    /// The signing secret (`whsec_…`) of the webhook endpoint `/stripe/webhook`.
    #[env("STRIPE_WEBHOOK_SECRET")]
    pub webhook_secret: Option<String>,
    /// The payment method types Checkout offers, comma separated; empty lets Stripe pick from the
    /// dashboard's settings.
    #[env("STRIPE_PAYMENT_METHOD_TYPES", default = "card")]
    pub payment_method_types: String,
    /// How old, in seconds, a signed webhook may be.
    #[env("STRIPE_WEBHOOK_TOLERANCE", default = 300)]
    pub webhook_tolerance: i64,
    /// The API base URL, only for a local test double.
    #[env("STRIPE_API_URL")]
    pub api_url: Option<String>,
}

/// Whether a key works in Stripe's test mode or in live mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Test,
    Live,
}

impl Mode {
    pub fn is_live(self) -> bool {
        self == Self::Live
    }
}

/// A secret key and the mode it belongs to. Its `Debug` never shows the key.
#[derive(Clone)]
pub struct SecretKey {
    pub key: String,
    pub mode: Mode,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SecretKey")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl SecretKey {
    /// A secret or restricted key, with its mode read from its prefix. Publishable keys,
    /// placeholders and keys with whitespace are refused.
    pub fn parse(key: &str) -> Option<Self> {
        let key = key.trim();

        if key.chars().any(char::is_whitespace) {
            return None;
        }

        let mode = if key.starts_with("sk_test_") || key.starts_with("rk_test_") {
            Mode::Test
        } else if key.starts_with("sk_live_") || key.starts_with("rk_live_") {
            Mode::Live
        } else {
            return None;
        };

        (key.len() > 8).then(|| Self {
            key: key.to_owned(),
            mode,
        })
    }
}

/// What the plugin runs with in one request: the switch, the keys and where they came from.
#[derive(Clone, Debug)]
pub struct Settings {
    pub enabled: bool,
    pub secret_key: Option<SecretKey>,
    pub webhook_secret: Option<String>,
    pub payment_method_types: Vec<String>,
    pub webhook_tolerance: i64,
    pub api_base: String,
}

impl StripeConfig {
    /// The current application's environment settings.
    pub fn current() -> Self {
        laravel::config().section::<Self>().clone()
    }
}

impl Settings {
    /// The environment's settings, the admin panel's saved keys filling what it leaves unset.
    pub async fn load() -> laravel::Result<Self> {
        let config = StripeConfig::current();
        let legacy = Legacy::load().await?;

        Ok(Self::from_parts(&config, &legacy))
    }

    /// The settings from the environment and the earlier admin settings.
    pub fn from_parts(config: &StripeConfig, legacy: &Legacy) -> Self {
        let secret_key = match filled(config.secret_key.as_deref()) {
            Some(key) => SecretKey::parse(&key),
            None => legacy.secret_key().as_deref().and_then(SecretKey::parse),
        };

        let webhook_secret = filled(config.webhook_secret.as_deref())
            .or_else(|| legacy.webhook_secret())
            .filter(|secret| secret != "0");

        Self {
            enabled: config.enabled,
            secret_key,
            webhook_secret,
            payment_method_types: config
                .payment_method_types
                .split(',')
                .map(str::trim)
                .filter(|kind| !kind.is_empty())
                .map(str::to_owned)
                .collect(),
            webhook_tolerance: config.webhook_tolerance.clamp(1, 3600),
            api_base: match filled(config.api_url.as_deref()) {
                Some(url) => url.trim_end_matches('/').to_owned(),
                None => "https://api.stripe.com".to_owned(),
            },
        }
    }
}

/// The settings the storefront's built-in Stripe method kept in the admin panel, read from the
/// default channel: the keys of the mode its `sandbox` switch chose, and whether it was switched
/// off there.
#[derive(Clone, Debug, Default)]
pub struct Legacy {
    pub sandbox: bool,
    pub active: Option<bool>,
    pub api_key: Option<String>,
    pub api_test_key: Option<String>,
    pub webhook_secret: Option<String>,
    pub webhook_test_secret: Option<String>,
}

impl Legacy {
    pub async fn load() -> laravel::Result<Self> {
        let core = core::load().await?;
        let channel = core.default_channel_code().map(str::to_owned);
        let read = |field: &str| {
            core.config_data_in(
                &format!("sales.payment_methods.{CODE}.{field}"),
                channel.as_deref(),
                None,
            )
        };

        Ok(Self {
            sandbox: core::config::is_truthy(&read("sandbox")),
            active: match read("active") {
                Value::Null => None,
                value => Some(core::config::is_truthy(&value)),
            },
            api_key: text(&read("api_key")),
            api_test_key: text(&read("api_test_key")),
            webhook_secret: text(&read("webhook_secret")),
            webhook_test_secret: text(&read("webhook_test_secret")),
        })
    }

    fn secret_key(&self) -> Option<String> {
        if self.sandbox {
            self.api_test_key.clone()
        } else {
            self.api_key.clone()
        }
    }

    fn webhook_secret(&self) -> Option<String> {
        if self.sandbox {
            self.webhook_test_secret.clone()
        } else {
            self.webhook_secret.clone()
        }
    }
}

/// A channel's presentation settings of the method, from the admin panel: title, description,
/// logo and sort order, and whether the channel switched the method off.
pub async fn channel_setting(field: &str) -> laravel::Result<Value> {
    Ok(core::load()
        .await?
        .config_data(&format!("sales.payment_methods.{CODE}.{field}")))
}

fn text(value: &Value) -> Option<String> {
    filled(Some(&core::config::display(value)))
}

fn filled(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> StripeConfig {
        StripeConfig {
            enabled: true,
            secret_key: None,
            webhook_secret: None,
            payment_method_types: "card".into(),
            webhook_tolerance: 300,
            api_url: None,
        }
    }

    #[test]
    fn reads_the_mode_from_the_key_and_refuses_anything_else() {
        assert_eq!(SecretKey::parse("sk_test_abc").unwrap().mode, Mode::Test);
        assert_eq!(SecretKey::parse("rk_live_abc").unwrap().mode, Mode::Live);
        assert!(
            SecretKey::parse("pk_test_abc").is_none(),
            "a publishable key cannot charge"
        );
        assert!(SecretKey::parse("API_TEST_KEY").is_none(), "a placeholder is no key");
        assert!(SecretKey::parse("sk_test_").is_none());
        assert!(SecretKey::parse("sk_test_a b").is_none());
        assert!(!format!("{:?}", SecretKey::parse("sk_test_secret").unwrap()).contains("secret"));
    }

    #[test]
    fn the_environment_wins_over_the_saved_admin_keys() {
        let legacy = Legacy {
            sandbox: true,
            api_test_key: Some("sk_test_saved".into()),
            webhook_test_secret: Some("whsec_saved".into()),
            api_key: Some("sk_live_saved".into()),
            ..Legacy::default()
        };

        let settings = Settings::from_parts(&config(), &legacy);
        assert_eq!(settings.secret_key.unwrap().key, "sk_test_saved");
        assert_eq!(settings.webhook_secret.as_deref(), Some("whsec_saved"));

        let mut config = config();
        config.secret_key = Some("sk_live_env".into());
        config.webhook_secret = Some("whsec_env".into());
        let settings = Settings::from_parts(&config, &legacy);
        assert_eq!(settings.secret_key.unwrap().mode, Mode::Live);
        assert_eq!(settings.webhook_secret.as_deref(), Some("whsec_env"));
    }

    #[test]
    fn splits_the_payment_method_types() {
        let mut config = config();
        config.payment_method_types = " card, sepa_debit ,".into();
        assert_eq!(
            Settings::from_parts(&config, &Legacy::default()).payment_method_types,
            ["card", "sepa_debit"]
        );

        config.payment_method_types = String::new();
        assert!(
            Settings::from_parts(&config, &Legacy::default())
                .payment_method_types
                .is_empty()
        );
    }
}
