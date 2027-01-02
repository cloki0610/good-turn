use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};

use schemars::JsonSchema;
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};

use super::{
    Condition, Item, NOT_GRADED, Problem, SearchParams, Sort,
    item::{COLUMNS, TABLES},
};

/// How the items relate to the search words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    /// There were no search words.
    Everything,
    /// Every item contains all the words.
    AllWords,
    /// Nothing contains all the words. These are the closest titles.
    Similar,
}

/// One value of a filter, and how many items choosing it would show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Facet {
    pub value: String,
    pub label: String,
    pub count: i64,
}

#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct Facets {
    pub categories: Vec<Facet>,
    pub conditions: Vec<Facet>,
    pub sizes: Vec<Facet>,
    pub stores: Vec<Facet>,
}

#[derive(Clone, Debug)]
pub struct SearchResults {
    pub items: Vec<Item>,
    pub total: i64,
    pub pages: i64,
    pub matched: Match,
    pub facets: Facets,
}

#[derive(Debug)]
pub enum SearchError {
    Invalid(Vec<Problem>),
    Database(sqlx::Error),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(problems) => write!(f, "invalid search: {problems:?}"),
            Self::Database(error) => write!(f, "database error during search: {error}"),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<sqlx::Error> for SearchError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Finds items that are for sale in live stores.
///
/// Two queries: one counts, one reads the page. When no item has all the
/// words, two more look for similar items.
pub async fn search(pool: &PgPool, params: &SearchParams) -> Result<SearchResults, SearchError> {
    let mut words = match &params.text {
        Some(text) => Words::All(text),
        None => Words::None,
    };
    let mut counts = count(pool, params, &words).await?;
    // Only the words decide this. "Shoes" in a size we lack is an honest zero.
    if let Words::All(text) = words
        && counts.before_filters == 0
    {
        words = Words::Similar {
            text,
            misspelt: misspelt(pool, text).await?,
        };
        counts = count(pool, params, &words).await?;
    }
    if !counts.unknown.is_empty() {
        return Err(SearchError::Invalid(counts.unknown));
    }

    let per_page = i64::from(params.per_page);
    let offset = i64::from(params.page - 1) * per_page;
    let items = if offset < counts.total {
        page(pool, params, &words, offset).await?
    } else {
        Vec::new()
    };
    Ok(SearchResults {
        items,
        total: counts.total,
        pages: (counts.total + per_page - 1) / per_page,
        matched: match words {
            Words::None => Match::Everything,
            Words::All(_) => Match::AllWords,
            Words::Similar { .. } => Match::Similar,
        },
        facets: counts.facets,
    })
}

/// How the search words are applied.
enum Words<'a> {
    None,
    All(&'a str),
    /// Any of the words, or a title with something spelt like the misspelt ones.
    Similar {
        text: &'a str,
        misspelt: Vec<String>,
    },
}

/// The words that no item contains, so they may be typing mistakes.
/// Short words are too alike to compare by spelling: "sofa" would offer a "soft toy".
async fn misspelt(pool: &PgPool, text: &str) -> Result<Vec<String>, sqlx::Error> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 5)
        .take(12)
        .map(str::to_lowercase)
        .collect();
    sqlx::query_scalar(
        "SELECT w FROM unnest($1::text[]) w WHERE NOT EXISTS (
             SELECT FROM items WHERE status = 'available' AND search_text @@ plainto_tsquery('english', w))",
    )
    .bind(words)
    .fetch_all(pool)
    .await
}

struct Counts {
    before_filters: i64,
    total: i64,
    facets: Facets,
    /// Categories or stores that were asked for and don't exist.
    unknown: Vec<Problem>,
}

/// Items that share every filterable value, or one category or store name.
#[derive(FromRow)]
struct Group {
    kind: String,
    category: Option<String>,
    condition: Option<String>,
    size: Option<String>,
    store: Option<String>,
    name: Option<String>,
    in_price: bool,
    n: i64,
}

/// Counts the items for each value of each filter. A filter's own choice is
/// ignored in its counts, so they show what choosing another value would add.
///
/// The database groups the items once, and the groups are added up here.
async fn count(pool: &PgPool, params: &SearchParams, words: &Words<'_>) -> Result<Counts, sqlx::Error> {
    let mut query = QueryBuilder::new(
        "SELECT 'items' AS kind, i.category, i.condition, i.size, i.store_slug AS store, NULL AS name, ",
    );
    push_price(&mut query, params);
    query.push(
        " AS in_price, count(*) AS n, 0 AS position FROM items i JOIN stores s ON s.slug = i.store_slug",
    );
    push_for_sale(&mut query, words);
    query.push(
        " GROUP BY 2, 3, 4, 5, 7 \
         UNION ALL SELECT 'category', slug, NULL, NULL, NULL, name, true, 0, position FROM categories \
         UNION ALL SELECT 'store', NULL, NULL, NULL, slug, name, true, 0, 0 FROM stores WHERE status = 'live' \
         ORDER BY position, name",
    );
    let groups: Vec<Group> = query.build_query_as().fetch_all(pool).await?;

    let mut counts = Counts {
        before_filters: 0,
        total: 0,
        facets: Facets::default(),
        unknown: Vec::new(),
    };
    let mut live_stores = Vec::new();
    for group in groups.iter().filter(|g| g.kind != "items") {
        let label = group.name.clone().unwrap_or_default();
        if let Some(value) = group.category.clone() {
            counts.facets.categories.push(Facet {
                value,
                label,
                count: 0,
            });
        } else if let Some(value) = group.store.clone() {
            live_stores.push(Facet {
                value,
                label,
                count: 0,
            });
        }
    }

    let wanted_sizes: Vec<_> = params.sizes.iter().map(|s| s.to_lowercase()).collect();
    let mut conditions: HashMap<&str, i64> = HashMap::new();
    let mut sizes: BTreeMap<String, Facet> = BTreeMap::new();
    for group in groups.iter().filter(|g| g.kind == "items") {
        counts.before_filters += group.n;
        if !group.in_price {
            continue;
        }
        let category = group.category.as_deref().unwrap_or_default();
        let condition = group.condition.as_deref().unwrap_or(NOT_GRADED);
        let size = group.size.as_ref().map(|s| s.to_lowercase());
        let store = group.store.as_deref().unwrap_or_default();

        let in_category = allows(&params.categories, category);
        let in_condition = allows(&params.conditions, condition);
        let in_size = allows(&wanted_sizes, size.as_deref().unwrap_or_default());
        let in_store = allows(&params.stores, store);

        if in_category && in_condition && in_size && in_store {
            counts.total += group.n;
        }
        if in_condition && in_size && in_store {
            add(&mut counts.facets.categories, category, group.n);
        }
        if in_category && in_size && in_store {
            *conditions.entry(condition).or_default() += group.n;
        }
        if in_category && in_condition && in_size {
            add(&mut live_stores, store, group.n);
        }
        if in_category
            && in_condition
            && in_store
            && let (Some(key), Some(value)) = (size, &group.size)
        {
            sizes
                .entry(key)
                .or_insert_with(|| Facet {
                    value: value.clone(),
                    label: value.clone(),
                    count: 0,
                })
                .count += group.n;
        }
    }
    counts.facets.sizes = sizes.into_values().collect();

    // Always the whole list, in order, so an agent can see which conditions exist.
    let all = Condition::ALL.map(|c| (c.code(), c.label()));
    counts.facets.conditions = all
        .into_iter()
        .chain([(NOT_GRADED, "Not graded yet")])
        .map(|(value, label)| Facet {
            value: value.into(),
            label: label.into(),
            count: conditions.get(value).copied().unwrap_or(0),
        })
        .collect();

    // A choice that now matches nothing must stay on the list, or it could not be undone.
    for size in &params.sizes {
        if !counts
            .facets
            .sizes
            .iter()
            .any(|f| f.value.to_lowercase() == size.to_lowercase())
        {
            counts.facets.sizes.push(Facet {
                value: size.clone(),
                label: size.clone(),
                count: 0,
            });
        }
    }
    if params
        .stores
        .iter()
        .any(|slug| !live_stores.iter().any(|f| f.value == *slug))
    {
        counts
            .unknown
            .push(Problem::new("store", "We don't have a store with that name."));
    }
    // There may be many stores, so list only the ones that matter to this search.
    live_stores.retain(|f| f.count > 0 || params.stores.contains(&f.value));
    counts.facets.stores = live_stores;
    if params
        .categories
        .iter()
        .any(|slug| !counts.facets.categories.iter().any(|f| f.value == *slug))
    {
        let slugs: Vec<_> = counts
            .facets
            .categories
            .iter()
            .map(|f| f.value.as_str())
            .collect();
        counts.unknown.push(Problem::new(
            "category",
            format!("Use one of: {}.", slugs.join(", ")),
        ));
    }
    Ok(counts)
}

fn allows(chosen: &[String], value: &str) -> bool {
    chosen.is_empty() || chosen.iter().any(|c| c == value)
}

fn add(facets: &mut [Facet], value: &str, count: i64) {
    if let Some(facet) = facets.iter_mut().find(|f| f.value == value) {
        facet.count += count;
    }
}

async fn page(
    pool: &PgPool,
    params: &SearchParams,
    words: &Words<'_>,
    offset: i64,
) -> Result<Vec<Item>, sqlx::Error> {
    let mut query = QueryBuilder::new("SELECT ");
    query.push(COLUMNS).push(TABLES);
    push_for_sale(&mut query, words);
    for push in [push_category, push_condition, push_size, push_store, push_price] {
        query.push(" AND ");
        push(&mut query, params);
    }

    query.push(" ORDER BY ");
    match (params.sort, words) {
        (Sort::PriceAsc, _) => {
            query.push("i.price_minor, i.id");
        }
        (Sort::PriceDesc, _) => {
            query.push("i.price_minor DESC, i.id DESC");
        }
        (Sort::Newest, _) | (Sort::Best, Words::None) => {
            query.push("i.created_at DESC, i.id DESC");
        }
        (Sort::Best, _) => {
            query.push("ts_rank(i.search_text, ");
            push_words(&mut query, words);
            query.push(")");
            if let Words::Similar { misspelt, .. } = words
                && !misspelt.is_empty()
            {
                query
                    .push(" + (SELECT coalesce(sum(word_similarity(w, i.title)) FILTER (WHERE w <% i.title), 0) FROM unnest(")
                    .push_bind(misspelt.clone())
                    .push("::text[]) w)");
            }
            query.push(" DESC, i.created_at DESC, i.id DESC");
        }
    }
    query
        .push(" LIMIT ")
        .push_bind(i64::from(params.per_page))
        .push(" OFFSET ")
        .push_bind(offset);

    let items: Vec<Item> = query.build_query_as().fetch_all(pool).await?;
    Ok(items.into_iter().map(Item::cleaned).collect())
}

type Query = QueryBuilder<Postgres>;

/// What is for sale and fits the words. Every other filter comes after this.
fn push_for_sale(query: &mut Query, words: &Words) {
    query.push(" WHERE i.status = 'available' AND s.status = 'live'");
    if matches!(words, Words::None) {
        return;
    }
    query.push(" AND (i.search_text @@ ");
    push_words(query, words);
    if let Words::Similar { misspelt, .. } = words
        && !misspelt.is_empty()
    {
        query
            .push(" OR i.title %> ANY(")
            .push_bind(misspelt.clone())
            .push(")");
    }
    query.push(")");
}

/// All the words for a normal search, any of them for a similar one.
fn push_words(query: &mut Query, words: &Words) {
    match words {
        Words::None => {
            query.push("''::tsquery");
        }
        Words::All(text) => {
            query
                .push("plainto_tsquery('english', ")
                .push_bind(text.to_string())
                .push(")");
        }
        Words::Similar { text, .. } => {
            query
                .push("replace(plainto_tsquery('english', ")
                .push_bind(text.to_string())
                .push(")::text, ' & ', ' | ')::tsquery");
        }
    }
}

fn push_category(query: &mut Query, params: &SearchParams) {
    push_any(query, "i.category", &params.categories);
}

fn push_store(query: &mut Query, params: &SearchParams) {
    push_any(query, "i.store_slug", &params.stores);
}

fn push_condition(query: &mut Query, params: &SearchParams) {
    push_any(query, "coalesce(i.condition, 'not-graded')", &params.conditions);
}

fn push_size(query: &mut Query, params: &SearchParams) {
    let sizes: Vec<_> = params.sizes.iter().map(|s| s.to_lowercase()).collect();
    push_any(query, "coalesce(lower(i.size), '')", &sizes);
}

/// `column` is always one of the fixed names above. Values are always bound.
fn push_any(query: &mut Query, column: &'static str, values: &[String]) {
    if values.is_empty() {
        query.push("true");
    } else {
        query
            .push(column)
            .push(" = ANY(")
            .push_bind(values.to_vec())
            .push(")");
    }
}

fn push_price(query: &mut Query, params: &SearchParams) {
    query.push("i.price_minor BETWEEN ");
    query.push_bind(params.min_price.unwrap_or(0));
    query.push(" AND ");
    query.push_bind(params.max_price.unwrap_or(i64::MAX));
    if let Some(total) = params.max_total {
        // With no postage set the total is unknown, so the item is left out.
        query
            .push(" AND coalesce(i.price_minor + i.postage_minor <= ")
            .push_bind(total)
            .push(", false)");
    }
}
