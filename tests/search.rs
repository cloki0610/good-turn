//! Runs against a real PostgreSQL. Each test gets its own empty database.

use good_turn::{
    catalog::{self, Match, SearchError, SearchParams, SearchResults},
    seed,
};
use sqlx::PgPool;

async fn find(pool: &PgPool, query: &str) -> SearchResults {
    let (params, problems) = SearchParams::parse(query);
    assert_eq!(problems, [], "{query}");
    catalog::search(pool, &params)
        .await
        .unwrap_or_else(|e| panic!("{query}: {e}"))
}

fn titles(results: &SearchResults) -> Vec<&str> {
    results.items.iter().map(|i| i.title.as_str()).collect()
}

fn count(facets: &[catalog::Facet], value: &str) -> i64 {
    facets
        .iter()
        .find(|f| f.value == value)
        .unwrap_or_else(|| panic!("no {value}"))
        .count
}

async fn run(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

#[sqlx::test]
async fn a_new_database_holds_no_content_and_can_be_searched(pool: PgPool) {
    let results = find(&pool, "").await;
    assert_eq!(results.total, 0);
    assert!(results.facets.categories.is_empty() && results.facets.stores.is_empty());
    assert_eq!(find(&pool, "q=sofas").await.total, 0);
}

#[sqlx::test]
async fn sample_stock_loads_twice_without_copies(pool: PgPool) {
    assert_eq!(seed::sample_stock(&pool).await.unwrap(), 15);
    let ids = titles_and_ids(&pool).await;
    seed::sample_stock(&pool).await.unwrap();
    assert_eq!(titles_and_ids(&pool).await, ids);
    assert_eq!(ids.len(), 15);
}

async fn titles_and_ids(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT title, public_id FROM items ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn words_match_all_forms_and_rank_titles_first(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let results = find(&pool, "q=nike+trainer").await;
    assert_eq!(results.matched, Match::AllWords);
    assert_eq!(results.total, 2);
    // "Keyboard" is in two titles, and "japanese" is in one description.
    assert_eq!(find(&pool, "q=keyboard").await.total, 2);
    assert_eq!(
        titles(&find(&pool, "q=japanese+keyboard").await),
        ["Red and grey keyboard"]
    );
}

#[sqlx::test]
async fn a_typing_mistake_finds_similar_items_and_says_so(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let results = find(&pool, "q=keybord").await;
    assert_eq!(results.matched, Match::Similar);
    assert!(titles(&results).contains(&"Red and grey keyboard"));

    // No item has all three words. The closest has two of them.
    let results = find(&pool, "q=black+running+shoes").await;
    assert_eq!(results.matched, Match::Similar);
    assert_eq!(titles(&results)[0], "Black leather shoes, UK 6");

    // A mistake beside a word we know still finds the right item first.
    assert_eq!(
        titles(&find(&pool, "q=red+keybord").await)[0],
        "Red and grey keyboard"
    );

    let results = find(&pool, "q=zzzzqqqq").await;
    assert_eq!((results.total, results.items.len()), (0, 0));
}

#[sqlx::test]
async fn filters_that_empty_a_good_search_do_not_switch_to_similar_items(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let results = find(&pool, "q=nike&size=UK+9").await;
    assert_eq!((results.matched, results.total), (Match::AllWords, 0));
    // The choice stays listed so it can be undone.
    assert_eq!(count(&results.facets.sizes, "UK 9"), 0);
    assert_eq!(count(&results.facets.sizes, "UK 6"), 2);
}

#[sqlx::test]
async fn filters_narrow_together_and_values_widen(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let clothes = find(&pool, "category=clothes-accessories&per_page=50").await;
    let both = find(
        &pool,
        "category=clothes-accessories&category=tech-gadgets&per_page=50",
    )
    .await;
    assert!(both.total > clothes.total);
    assert_eq!(clothes.total, clothes.items.len() as i64);
    assert!(
        clothes
            .items
            .iter()
            .all(|i| i.category_slug == "clothes-accessories")
    );

    let priced = find(&pool, "min_price=45&max_price=60&size=uk+6&sort=price_asc").await;
    let prices: Vec<_> = priced.items.iter().map(|i| i.price_minor).collect();
    assert_eq!(prices, [4500, 5000, 6000, 6000]);

    let new = find(&pool, "condition=new").await;
    assert_eq!(new.total, 2);
    let either = find(&pool, "condition=new&condition=not-graded").await;
    assert_eq!(either.total, 15);
}

#[sqlx::test]
async fn counts_match_what_each_choice_returns(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let base = "category=clothes-accessories&max_price=60";
    let results = find(&pool, base).await;
    for facet in &results.facets.categories {
        let chosen = find(&pool, &format!("category={}&max_price=60", facet.value)).await;
        assert_eq!(facet.count, chosen.total, "category {}", facet.value);
    }
    for (name, facets) in [
        ("condition", &results.facets.conditions),
        ("size", &results.facets.sizes),
        ("store", &results.facets.stores),
    ] {
        assert!(!facets.is_empty());
        for facet in facets {
            let chosen = find(&pool, &format!("{base}&{name}={}", facet.value.replace(' ', "+"))).await;
            assert_eq!(facet.count, chosen.total, "{name} {}", facet.value);
        }
    }
}

#[sqlx::test]
async fn pages_cover_every_item_once(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    // Every item at one price, so only the tie-break keeps pages apart.
    run(&pool, "UPDATE items SET price_minor = 500").await;
    for sort in ["best", "newest", "price_asc", "price_desc"] {
        let mut seen = Vec::new();
        for page in 1..=4 {
            let results = find(&pool, &format!("sort={sort}&per_page=4&page={page}")).await;
            assert_eq!((results.total, results.pages), (15, 4));
            seen.extend(results.items.into_iter().map(|i| i.public_id));
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 15, "{sort}");
    }
    assert!(find(&pool, "page=200").await.items.is_empty());
}

#[sqlx::test]
async fn only_items_for_sale_in_live_stores_are_found(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    run(
        &pool,
        "INSERT INTO stores (slug, name, status) VALUES ('new-shop', 'New Shop', 'live')",
    )
    .await;
    run(
        &pool,
        "UPDATE items SET store_slug = 'new-shop' WHERE sku IN ('rs1866149', 'rs7881483')",
    )
    .await;
    assert_eq!(find(&pool, "store=new-shop").await.total, 2);
    assert_eq!(find(&pool, "q=sofa").await.total, 1);
    let id = find(&pool, "q=sofa").await.items[0].public_id.clone();

    // A sold item leaves the search, but its link still works.
    run(&pool, "UPDATE items SET status = 'sold' WHERE sku = 'rs1866149'").await;
    assert_eq!(find(&pool, "q=sofa").await.total, 0);
    assert_eq!(catalog::get(&pool, &id).await.unwrap().unwrap().status, "sold");

    run(&pool, "UPDATE items SET status = 'draft' WHERE sku = 'rs1866149'").await;
    assert!(catalog::get(&pool, &id).await.unwrap().is_none());

    // Pausing a store hides its items everywhere, and the store itself.
    run(
        &pool,
        "UPDATE items SET status = 'available' WHERE sku = 'rs1866149'",
    )
    .await;
    run(
        &pool,
        "UPDATE stores SET status = 'paused' WHERE slug = 'new-shop'",
    )
    .await;
    assert_eq!(find(&pool, "").await.total, 13);
    assert!(catalog::get(&pool, &id).await.unwrap().is_none());
    let (params, _) = SearchParams::parse("store=new-shop");
    assert!(matches!(
        catalog::search(&pool, &params).await,
        Err(SearchError::Invalid(_))
    ));
}

#[sqlx::test]
async fn unknown_categories_and_stores_are_named(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let (params, _) = SearchParams::parse("category=boats&store=nobody");
    let Err(SearchError::Invalid(problems)) = catalog::search(&pool, &params).await else {
        panic!("expected problems");
    };
    let fields: Vec<_> = problems.iter().map(|p| p.field.as_str()).collect();
    assert_eq!(fields, ["store", "category"]);
}

#[sqlx::test]
async fn awkward_words_are_only_ever_words(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    for text in [
        "'; DROP TABLE items; --",
        "' OR '1'='1",
        "a & b | !c <-> (d:*)",
        "\\'\\\\:",
        "the",
        "\"unclosed",
        "%_%",
        "20 x 80 cm",
        "UK-6 / size:L",
        "http://example.com/?a=b&c=d",
        "🧸 茶",
        "it's",
    ] {
        let params = SearchParams {
            text: Some(text.into()),
            ..Default::default()
        };
        catalog::search(&pool, &params)
            .await
            .unwrap_or_else(|e| panic!("{text}: {e}"));
    }
    assert_eq!(find(&pool, "").await.total, 15);
}

#[sqlx::test]
async fn a_total_limit_counts_postage_and_skips_unknown_postage(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    // Trainers at 60.00 cost 64.50 with postage.
    assert_eq!(find(&pool, "q=nike&max_price=60").await.total, 2);
    assert_eq!(find(&pool, "q=nike&max_total=64.49").await.total, 0);
    assert_eq!(find(&pool, "q=nike&max_total=64.50").await.total, 2);
    // The necklace costs 8.50, and nobody has said what postage adds.
    assert_eq!(find(&pool, "q=necklace&max_price=10").await.total, 1);
    let results = find(&pool, "q=necklace&max_total=1000").await;
    assert_eq!((results.matched, results.total), (Match::AllWords, 0));
}
