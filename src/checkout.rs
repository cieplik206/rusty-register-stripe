//! What a Checkout Session charges for an order: a line per item, the shipping and the tax, less
//! the discount, in Stripe's minor units, adding up exactly to the order's grand total.
//!
//! Each amount is rounded to the currency's minor unit on its own, so the lines can miss the
//! grand total by a unit or two. The difference is never left to chance: a shortfall is charged on
//! a rounding line, an excess is added to the discount, and the session always charges the grand
//! total the order was placed at.

use laravel::numeric::Decimal;

use crate::money::Currency;

/// Stripe takes at most 100 line items in a payment session; the items, shipping, tax and
/// rounding lines must fit.
const MAX_ITEM_LINES: usize = 96;

/// One line of the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub name: String,
    /// The price of one unit, in minor units.
    pub unit_amount: i64,
    pub quantity: i64,
}

impl Line {
    pub fn amount(&self) -> i64 {
        self.unit_amount * self.quantity
    }
}

/// An item of the order as the session lists it.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub quantity: i64,
    /// The row total before tax and discount.
    pub total: Decimal,
}

/// The order's amounts in its own currency.
#[derive(Clone, Debug)]
pub struct Amounts {
    pub items: Vec<Item>,
    pub shipping: Decimal,
    pub tax: Decimal,
    pub discount: Decimal,
    pub grand_total: Decimal,
}

/// The names of the lines that are not items.
#[derive(Clone, Debug)]
pub struct Labels {
    pub shipping: String,
    pub tax: String,
    pub rounding: String,
    /// The single line the items fold into when there are too many of them.
    pub order: String,
}

/// What the session charges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Charge {
    pub lines: Vec<Line>,
    /// The coupon's `amount_off`, zero for none.
    pub discount: i64,
    pub total: i64,
}

impl Charge {
    /// What Stripe will charge: the lines less the discount.
    pub fn charged(&self) -> i64 {
        self.lines.iter().map(Line::amount).sum::<i64>() - self.discount
    }
}

/// Why an order cannot be charged in one Checkout Session.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChargeError {
    #[error("An amount of the order is negative or out of range.")]
    InvalidAmount,
    #[error("Stripe does not take {0} minor units in one charge.")]
    NotChargeable(i64),
}

/// The lines and discount that charge the order's grand total exactly.
pub fn charge(currency: &Currency, amounts: &Amounts, labels: &Labels) -> Result<Charge, ChargeError> {
    let minor = |amount: &Decimal| currency.minor_units(amount).ok_or(ChargeError::InvalidAmount);
    let total = minor(&amounts.grand_total)?;

    if !currency.accepts(total) {
        return Err(ChargeError::NotChargeable(total));
    }

    let mut items = Vec::new();
    for item in &amounts.items {
        let amount = minor(&item.total)?;

        if amount == 0 || item.quantity <= 0 {
            continue;
        }

        let name = line_name(&item.name);
        let unit = amount / item.quantity;

        items.push(if amount % item.quantity == 0 && unit % currency.step == 0 {
            Line {
                name,
                unit_amount: unit,
                quantity: item.quantity,
            }
        } else {
            Line {
                name: line_name(&format!("{} × {}", item.name, item.quantity)),
                unit_amount: amount,
                quantity: 1,
            }
        });
    }

    if items.len() > MAX_ITEM_LINES {
        items = vec![Line {
            name: line_name(&labels.order),
            unit_amount: items.iter().map(Line::amount).sum(),
            quantity: 1,
        }];
    }

    let mut lines = items;

    for (label, amount) in [(&labels.shipping, &amounts.shipping), (&labels.tax, &amounts.tax)] {
        let amount = minor(amount)?;

        if amount > 0 {
            lines.push(Line {
                name: line_name(label),
                unit_amount: amount,
                quantity: 1,
            });
        }
    }

    let mut discount = minor(&amounts.discount)?;
    let listed: i64 = lines.iter().map(Line::amount).sum();
    let difference = total - (listed - discount);

    if difference > 0 {
        lines.push(Line {
            name: line_name(&labels.rounding),
            unit_amount: difference,
            quantity: 1,
        });
    } else {
        discount -= difference;
    }

    let charge = Charge { lines, discount, total };

    if charge.charged() != total || charge.lines.is_empty() || charge.discount < 0 {
        return Err(ChargeError::InvalidAmount);
    }

    Ok(charge)
}

/// A product name Stripe accepts: not empty, at most 250 characters.
fn line_name(name: &str) -> String {
    let name = name.trim();

    if name.is_empty() {
        return "-".to_owned();
    }

    name.chars().take(250).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    fn labels() -> Labels {
        Labels {
            shipping: "Shipping".into(),
            tax: "Tax".into(),
            rounding: "Rounding".into(),
            order: "Order #1".into(),
        }
    }

    fn item(name: &str, quantity: i64, total: &str) -> Item {
        Item {
            name: name.into(),
            quantity,
            total: decimal(total),
        }
    }

    fn amounts(items: Vec<Item>, shipping: &str, tax: &str, discount: &str, grand_total: &str) -> Amounts {
        Amounts {
            items,
            shipping: decimal(shipping),
            tax: decimal(tax),
            discount: decimal(discount),
            grand_total: decimal(grand_total),
        }
    }

    #[test]
    fn charges_the_items_shipping_and_tax_less_the_discount() {
        let usd = Currency::of("USD").unwrap();
        let charge = charge(
            &usd,
            &amounts(
                vec![item("Shirt", 2, "40.00"), item("Hat", 1, "15.50")],
                "10.00",
                "5.00",
                "7.75",
                "62.75",
            ),
            &labels(),
        )
        .unwrap();

        assert_eq!(
            charge.lines,
            vec![
                Line {
                    name: "Shirt".into(),
                    unit_amount: 2000,
                    quantity: 2
                },
                Line {
                    name: "Hat".into(),
                    unit_amount: 1550,
                    quantity: 1
                },
                Line {
                    name: "Shipping".into(),
                    unit_amount: 1000,
                    quantity: 1
                },
                Line {
                    name: "Tax".into(),
                    unit_amount: 500,
                    quantity: 1
                },
            ]
        );
        assert_eq!(charge.discount, 775);
        assert_eq!(charge.charged(), 6275);
    }

    #[test]
    fn lists_a_row_whose_unit_price_is_not_whole_as_one_line() {
        let usd = Currency::of("USD").unwrap();

        let charge = charge_of(&usd, vec![item("Pen", 3, "250.00")], "0", "0", "0", "250.00");
        assert_eq!(
            charge.lines[0],
            Line {
                name: "Pen × 3".into(),
                unit_amount: 25000,
                quantity: 1
            },
            "83.3333 a unit is no whole cent"
        );

        let charge = charge_of(&usd, vec![item("Pen", 4, "100.00")], "0", "0", "0", "100.00");
        assert_eq!(charge.lines[0].unit_amount, 2500);
        assert_eq!(charge.lines[0].quantity, 4);
    }

    fn charge_of(
        currency: &Currency,
        items: Vec<Item>,
        shipping: &str,
        tax: &str,
        discount: &str,
        total: &str,
    ) -> Charge {
        charge(currency, &amounts(items, shipping, tax, discount, total), &labels()).unwrap()
    }

    #[test]
    fn makes_up_a_rounding_difference_either_way() {
        let usd = Currency::of("USD").unwrap();

        // 30.5976 tax rounds to 30.60, the order was totalled at 30.59 on top.
        let short = charge_of(&usd, vec![item("Lamp", 1, "100.00")], "4.99", "30.5976", "0", "135.58");
        assert_eq!(short.charged(), 13558);
        assert_eq!(short.discount, 1, "an excess goes to the discount");

        let over = charge_of(&usd, vec![item("Lamp", 1, "100.004")], "0", "0.004", "0", "100.01");
        assert_eq!(over.charged(), 10001);
        assert_eq!(over.lines.last().unwrap().name, "Rounding");
        assert_eq!(over.lines.last().unwrap().unit_amount, 1);
    }

    #[test]
    fn charges_zero_and_three_decimal_currencies_in_their_own_units() {
        let jpy = Currency::of("JPY").unwrap();
        let charge = charge_of(&jpy, vec![item("Tea", 2, "3000")], "500", "0", "0", "3500");
        assert_eq!(charge.lines[0].unit_amount, 1500);
        assert_eq!(charge.charged(), 3500);

        let kwd = Currency::of("KWD").unwrap();
        let charge = charge_of(&kwd, vec![item("Tea", 1, "12.345")], "0", "0", "0", "12.35");
        assert!(charge.lines.iter().all(|line| line.unit_amount % 10 == 0));
        assert_eq!(charge.charged(), 12350);
    }

    #[test]
    fn folds_many_items_into_one_line() {
        let usd = Currency::of("USD").unwrap();
        let items = (0..120)
            .map(|index| item(&format!("Item {index}"), 1, "1.00"))
            .collect();
        let charge = charge_of(&usd, items, "2.00", "0", "0", "122.00");

        assert_eq!(charge.lines.len(), 2);
        assert_eq!(charge.lines[0].name, "Order #1");
        assert_eq!(charge.lines[0].unit_amount, 12000);
    }

    #[test]
    fn refuses_what_stripe_cannot_charge() {
        let usd = Currency::of("USD").unwrap();
        let error = charge(
            &usd,
            &amounts(vec![item("Gum", 1, "0.20")], "0", "0", "0", "0.20"),
            &labels(),
        );
        assert_eq!(error, Err(ChargeError::NotChargeable(20)));

        let error = charge(
            &usd,
            &amounts(vec![item("Gum", 1, "-5")], "0", "0", "0", "5.00"),
            &labels(),
        );
        assert_eq!(error, Err(ChargeError::InvalidAmount));
    }
}
