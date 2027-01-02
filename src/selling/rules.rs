//! What a listing must say. These rules hold whatever a seller's AI app was told.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use super::payment_link;
use crate::catalog::{Condition, Problem, clean, pounds};

/// The facts a seller can set. A fact that is left out stays as it is.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Facts {
    /// What the item is, in a few plain words, such as "Black leather shoes, UK 6". At most 120 characters.
    pub title: Option<String>,
    /// An honest description. Do not put faults only here. At most 4000 characters.
    pub description: Option<String>,
    /// One of: clothes-accessories, home-decoration, tech-gadgets, bath-beauty.
    pub category: Option<String>,
    /// One of: new, like-new, good, fair, for-parts. Ask the seller. Never guess it.
    pub condition: Option<String>,
    /// Price in pounds, without postage.
    #[schemars(range(min = 0.01, max = 1_000_000))]
    pub price: Option<f64>,
    /// Postage in pounds. 0 means free. Ask the seller. Never guess it.
    #[schemars(range(min = 0, max = 1_000_000))]
    pub postage: Option<f64>,
    /// Size as written on the item, such as "UK 6". An empty text removes it.
    pub size: Option<String>,
    /// Measurements with units, such as "80 x 90 x 60 cm". An empty text removes them.
    pub measurements: Option<String>,
    /// Every known fault, one in each entry. This replaces the whole list.
    #[schemars(length(max = 20))]
    pub faults: Option<Vec<String>>,
    /// True only when the seller has said that there are no known faults.
    pub no_known_faults: Option<bool>,
    /// What the seller does not know or has not checked, one in each entry. This replaces the whole list.
    #[schemars(length(max = 20))]
    pub unknowns: Option<Vec<String>>,
    /// Where the item came from, such as "Bought new by the seller in 2021".
    pub source: Option<String>,
    /// The seller's own payment link for this one item, for price and postage together. It must be
    /// limited to one payment. Stripe, Wise Business and Monzo Business links are accepted.
    pub payment_link: Option<String>,
}

/// A listing as its owner sees it.
#[derive(Clone, Debug, FromRow, Serialize)]
pub struct Listing {
    #[serde(skip)]
    pub(super) id: i64,
    pub public_id: String,
    /// Goes up with every change.
    pub version: i32,
    pub status: String,
    pub title: String,
    pub description: String,
    pub category: Option<String>,
    pub condition: Option<String>,
    pub price_minor: Option<i64>,
    pub postage_minor: Option<i64>,
    pub size: Option<String>,
    pub measurements: Option<String>,
    pub faults: Vec<String>,
    pub no_known_faults: bool,
    pub unknowns: Vec<String>,
    pub source: Option<String>,
    pub photo: Option<String>,
    pub payment_link: Option<String>,
    pub payment_link_confirmed: bool,
}

pub(super) const COLUMNS: &str = "id, public_id, version, status, title, description, category, condition, price_minor, \
    postage_minor, size, measurements, faults, no_known_faults, unknowns, source, photo, payment_link, \
    payment_link_confirmed";

impl Listing {
    /// Sets the facts given and lists everything wrong with them.
    ///
    /// A payment link is made for one amount. So a new price or postage cost
    /// needs a new link, and the owner has to confirm any new link.
    pub(super) fn apply(&mut self, facts: Facts) -> Vec<Problem> {
        let mut problems = Vec::new();
        let old_total = (self.price_minor, self.postage_minor);
        let p = &mut problems;

        if let Some(title) = facts.title {
            match text("title", &title, 120, p) {
                Some(title) => self.title = title.replace('\n', " "),
                None => p.push(Problem::new("title", "Say what the item is.")),
            }
        }
        if let Some(value) = facts.description {
            self.description = text("description", &value, 4000, p).unwrap_or_default();
        }
        for (field, slot, value, max) in [
            ("size", &mut self.size, facts.size, 20),
            ("measurements", &mut self.measurements, facts.measurements, 120),
            ("source", &mut self.source, facts.source, 200),
        ] {
            if let Some(value) = value {
                *slot = text(field, &value, max, p);
            }
        }
        // The database knows the categories, so it is checked there.
        if let Some(category) = facts.category {
            self.category = Some(category);
        }
        if let Some(code) = facts.condition {
            if Condition::from_code(&code).is_none() {
                let codes = Condition::ALL.map(Condition::code).join(", ");
                p.push(Problem::new("condition", format!("Use one of: {codes}.")));
            }
            self.condition = Some(code);
        }
        if let Some(value) = facts.price {
            match pounds(&value.to_string()).filter(|minor| *minor > 0) {
                Some(minor) => self.price_minor = Some(minor),
                None => p.push(Problem::new(
                    "price",
                    "Use an amount above 0, such as 20 or 12.50.",
                )),
            }
        }
        if let Some(value) = facts.postage {
            match pounds(&value.to_string()) {
                Some(minor) => self.postage_minor = Some(minor),
                None => p.push(Problem::new(
                    "postage",
                    "Use an amount such as 3.50, or 0 when it is free.",
                )),
            }
        }

        if let Some(faults) = facts.faults {
            self.faults = list("faults", &faults, p);
            self.no_known_faults &= self.faults.is_empty();
        }
        if let Some(none) = facts.no_known_faults {
            if none && !self.faults.is_empty() {
                p.push(Problem::new(
                    "no_known_faults",
                    "This item has faults listed. Remove them first if they are wrong.",
                ));
            }
            self.no_known_faults = none;
        }
        if let Some(unknowns) = facts.unknowns {
            self.unknowns = list("unknowns", &unknowns, p);
        }

        let new_link = facts.payment_link.and_then(|link| {
            payment_link::check(&link)
                .map_err(|message| p.push(Problem::new("payment_link", message)))
                .ok()
        });
        let same_link = new_link.is_some() && new_link == self.payment_link;
        let was_priced = old_total.0.is_some() && old_total.1.is_some();
        if was_priced && old_total != (self.price_minor, self.postage_minor) && self.payment_link.is_some() {
            if same_link || (new_link.is_none() && self.status != "draft") {
                p.push(Problem::new(
                    "payment_link",
                    "The price or postage changed, so the seller needs to make a new payment link for the new \
                     total. Send it in the same call.",
                ));
            }
            self.payment_link = None;
            self.payment_link_confirmed = false;
        }
        if let Some(link) = new_link
            && !same_link
        {
            self.payment_link = Some(link);
            self.payment_link_confirmed = false;
        }
        problems
    }

    /// What the payment link must charge, in pence. `None` until both parts are set.
    pub fn total_minor(&self) -> Option<i64> {
        Some(self.price_minor? + self.postage_minor?)
    }

    /// The name of the service behind the payment link.
    pub fn provider(&self) -> Option<&'static str> {
        self.payment_link.as_deref().map(payment_link::provider)
    }

    /// What is still needed before this can go on sale.
    pub fn missing(&self) -> Vec<Problem> {
        let needs = [
            (self.description.is_empty(), "description", "Describe the item."),
            (self.category.is_none(), "category", "Choose a category."),
            (
                self.condition.is_none(),
                "condition",
                "Ask the seller for the condition.",
            ),
            (
                self.price_minor.is_none(),
                "price",
                "Ask the seller for the price.",
            ),
            (
                self.postage_minor.is_none(),
                "postage",
                "Ask the seller what postage costs. Use 0 if it is free.",
            ),
            (
                self.faults.is_empty() && !self.no_known_faults,
                "faults",
                "List the faults, or set no_known_faults once the seller says there are none.",
            ),
            (
                self.source.is_none(),
                "source",
                "Ask the seller where the item came from.",
            ),
            (
                self.photo.is_none(),
                "photo",
                "The seller adds a photo on the item's page on Good Turn's website. Give them seller_page.",
            ),
            (
                self.payment_link.is_none(),
                "payment_link",
                "The seller makes a payment link for the price and postage together, limited to one payment.",
            ),
            (
                self.payment_link.is_some() && !self.payment_link_confirmed,
                "payment_link",
                "The seller confirms the payment link on the item's page on Good Turn's website. Give them seller_page.",
            ),
        ];
        needs
            .into_iter()
            .filter(|(missing, ..)| *missing)
            .map(|(_, field, message)| Problem::new(field, message))
            .collect()
    }
}

/// Cleans a seller's words. `None` means nothing was left.
pub(super) fn text(field: &str, value: &str, max: usize, problems: &mut Vec<Problem>) -> Option<String> {
    let value = clean(value).trim().to_owned();
    if value.chars().count() > max {
        problems.push(Problem::new(field, format!("Use at most {max} characters.")));
    }
    if has_link(&value) {
        problems.push(Problem::new(
            field,
            "Remove the web address. The payment link has its own field.",
        ));
    }
    if has_bank_details(&value) {
        problems.push(Problem::new(
            field,
            "Remove the bank details. Buyers pay only through the payment link.",
        ));
    }
    (!value.is_empty()).then_some(value)
}

fn list(field: &str, values: &[String], problems: &mut Vec<Problem>) -> Vec<String> {
    if values.len() > 20 {
        problems.push(Problem::new(field, "Give at most 20."));
        return Vec::new();
    }
    values
        .iter()
        .filter_map(|value| text(field, value, 200, problems))
        .collect()
}

fn has_link(text: &str) -> bool {
    let text = text.to_lowercase();
    ["http://", "https://", "www."]
        .iter()
        .any(|mark| text.contains(mark))
}

/// A sort code together with an account number, or a UK IBAN. A sort code alone
/// looks like measurements, so it is let through.
fn has_bank_details(text: &str) -> bool {
    let digits: Vec<&str> = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .collect();
    let account = digits.iter().any(|run| run.len() == 8);
    let sort_code = digits.iter().any(|run| run.len() == 6)
        || digits
            .windows(3)
            .any(|three| three.iter().all(|run| run.len() == 2));
    let packed: Vec<u8> = text.bytes().filter(u8::is_ascii_alphanumeric).collect();
    let iban = packed.windows(22).any(|w| {
        w[..2].eq_ignore_ascii_case(b"GB")
            && w[2..4].iter().all(u8::is_ascii_digit)
            && w[4..8].iter().all(u8::is_ascii_alphabetic)
            && w[8..].iter().all(u8::is_ascii_digit)
    });
    (account && sort_code) || iban
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bank_details_are_spotted_and_measurements_are_not() {
        for bad in [
            "Pay 12-34-56 12345678",
            "sort 123456, acc 12345678",
            "12 34 56 / 12345678",
            "GB29 NWBK 6016 1331 9268 19",
        ] {
            assert!(has_bank_details(bad), "{bad}");
        }
        for good in [
            "20-30-40 cm",
            "80 x 90 x 60 cm, bought 2021",
            "Serial 12345678",
            "Model 123456",
        ] {
            assert!(!has_bank_details(good), "{good}");
        }
    }
}
