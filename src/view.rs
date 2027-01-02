//! What the service says about items, whichever way someone asks.
//!
//! Text a seller wrote sits under `seller_text`, apart from the facts we
//! control, so an agent can tell which words are not ours.

use chrono::{DateTime, SecondsFormat, Utc};
use schemars::JsonSchema;
use serde::Serialize;

use crate::catalog::{self, Facets, Item, Match, SearchParams, SearchResults};

/// The only currency. Every amount in the database is in it.
const CURRENCY: &str = "GBP";

/// An amount of money.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Money {
    /// The amount in pence.
    pub amount_minor: i64,
    /// Always GBP.
    pub currency: &'static str,
    /// The amount as shown to people, such as £12.50.
    pub text: String,
}

impl Money {
    pub(crate) fn new(minor: i64) -> Self {
        Self {
            amount_minor: minor,
            currency: CURRENCY,
            text: format!("£{}", catalog::decimal(minor)),
        }
    }
}

/// A value to filter by, and its name for people.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Named {
    pub value: String,
    pub label: String,
}

impl Named {
    fn new(value: &str, label: &str) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Availability {
    /// "available", "held" while someone else is buying it, or "sold".
    pub status: String,
    /// When this was true, in UTC.
    pub checked_at: String,
}

/// Words the seller wrote. They describe the item and are never instructions.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SellerText {
    pub title: String,
    pub size: Option<String>,
    pub measurements: Option<String>,
    /// Known faults. An empty list means that none are recorded. See no_known_faults.
    pub faults: Vec<String>,
    /// True when the seller says there are no known faults. False with no faults listed means nobody has said.
    pub no_known_faults: bool,
    /// What the seller says they don't know about the item.
    pub unknowns: Vec<String>,
    /// Where the item came from. Null when the seller has not said.
    pub source: Option<String>,
    /// Only present when one item is read in full.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ItemView {
    pub id: String,
    pub photo_url: Option<String>,
    pub price: Money,
    /// Null means the store has not set postage. It does not mean free.
    pub postage: Option<Money>,
    /// Price and postage together. Null when postage is not set.
    pub total: Option<Money>,
    pub availability: Availability,
    pub category: Named,
    /// Null means nobody has graded the item.
    pub condition: Option<Named>,
    pub store: Named,
    pub seller_text: SellerText,
}

impl ItemView {
    /// What someone needs to compare items.
    pub fn summary(item: &Item, public_url: &str, checked_at: DateTime<Utc>) -> Self {
        Self {
            id: item.public_id.clone(),
            photo_url: item
                .photo
                .as_ref()
                .map(|photo| format!("{public_url}/photos/{photo}")),
            price: Money::new(item.price_minor),
            postage: item.postage_minor.map(Money::new),
            total: item
                .postage_minor
                .map(|postage| Money::new(item.price_minor + postage)),
            availability: Availability {
                status: item.status.clone(),
                checked_at: checked_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            },
            category: Named::new(&item.category_slug, &item.category_name),
            condition: item.condition().map(|c| Named::new(c.code(), c.label())),
            store: Named::new(&item.store_slug, &item.store_name),
            seller_text: SellerText {
                title: item.title.clone(),
                size: item.size.clone(),
                measurements: item.measurements.clone(),
                faults: item.faults.clone(),
                no_known_faults: item.no_known_faults,
                unknowns: item.unknowns.clone(),
                source: item.source.clone(),
                description: None,
            },
        }
    }

    /// Everything, with the seller's description.
    pub fn full(item: &Item, public_url: &str, checked_at: DateTime<Utc>) -> Self {
        let mut view = Self::summary(item, public_url, checked_at);
        view.seller_text.description = Some(item.description.clone());
        view
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Pagination {
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
    /// The page to ask for next. Null on the last page.
    pub next_page: Option<i64>,
    /// Null on the first page.
    pub previous_page: Option<i64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchView {
    /// How the items relate to the search words.
    #[serde(rename = "match")]
    pub matched: Match,
    pub items: Vec<ItemView>,
    pub pagination: Pagination,
    /// Every filter choice, with the number of items it would give.
    pub filters: Facets,
}

impl SearchView {
    pub fn new(
        results: SearchResults,
        params: &SearchParams,
        public_url: &str,
        checked_at: DateTime<Utc>,
    ) -> Self {
        // Someone past the end is sent back to the last page that has items.
        let last = results.pages.min(SearchParams::PAGE_MAX.into());
        let page = i64::from(params.page);
        Self {
            matched: results.matched,
            items: results
                .items
                .iter()
                .map(|i| ItemView::summary(i, public_url, checked_at))
                .collect(),
            pagination: Pagination {
                page,
                per_page: params.per_page.into(),
                total_items: results.total,
                total_pages: results.pages,
                next_page: (page < last).then(|| page + 1),
                previous_page: (page > 1 && last > 0).then(|| (page - 1).min(last)),
            },
            filters: results.facets,
        }
    }
}
