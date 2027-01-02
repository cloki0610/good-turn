//! What sellers can do, and above all what they can't.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use good_turn::{
    catalog::{self, SearchParams},
    config::Config,
    seed,
    selling::{self, Facts, Listing, Refusal, Seller},
    web,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const TOKEN: &str = "a-long-test-token";

async fn open_store(pool: &PgPool, subject: &str) -> Seller {
    let seller = selling::sign_in(pool, "test", subject).await.unwrap();
    let email = "shop@example.com";
    selling::update_store(pool, seller, "Attic finds", email, "Within 14 days.")
        .await
        .unwrap();
    seller
}

fn boots(link: &str) -> Facts {
    Facts {
        title: Some("Brown walking boots, UK 6".into()),
        description: Some("Leather boots, worn for two winters.".into()),
        category: Some("clothes-accessories".into()),
        condition: Some("good".into()),
        price: Some(20.0),
        postage: Some(4.5),
        size: Some("UK 6".into()),
        faults: Some(vec!["Scuff on the left heel".into()]),
        source: Some("Bought new by the seller in 2021".into()),
        payment_link: Some(format!("https://buy.stripe.com/{link}")),
        ..Default::default()
    }
}

/// Does what the photo and payment link pages will do.
async fn finish_on_the_website(pool: &PgPool, listing: &Listing) {
    sqlx::query(
        "UPDATE items SET photo = 'rs2850487.jpg', payment_link_confirmed = true WHERE public_id = $1",
    )
    .bind(&listing.public_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn on_sale(pool: &PgPool, seller: Seller, name: &str) -> Listing {
    let draft = selling::draft(pool, seller, name, boots(name)).await.unwrap();
    finish_on_the_website(pool, &draft).await;
    selling::publish(pool, seller, &draft.public_id, draft.version)
        .await
        .unwrap()
        .1
}

async fn set_status(pool: &PgPool, id: &str, status: &str) {
    sqlx::query("UPDATE items SET status = $2 WHERE public_id = $1")
        .bind(id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

async fn for_sale(pool: &PgPool) -> i64 {
    let params = SearchParams {
        text: Some("walking boots".into()),
        ..Default::default()
    };
    catalog::search(pool, &params).await.unwrap().total
}

fn fields(result: Result<Listing, Refusal>) -> Vec<String> {
    match result {
        Err(Refusal::Invalid(problems)) => problems.into_iter().map(|p| p.field).collect(),
        other => panic!("{other:?}"),
    }
}

#[sqlx::test]
async fn an_item_goes_from_draft_to_sold(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = open_store(&pool, "a").await;
    let listing = on_sale(&pool, seller, "boots").await;

    // Buyers see nothing until Good Turn has checked the store.
    assert_eq!(for_sale(&pool).await, 0);
    assert!(catalog::get(&pool, &listing.public_id).await.unwrap().is_none());
    assert!(
        selling::set_store_status(&pool, "attic-finds", "live")
            .await
            .unwrap()
    );
    assert_eq!(for_sale(&pool).await, 1);

    let id = &listing.public_id;
    assert!(selling::confirm_payment(&pool, seller, id, true).await.is_err());
    set_status(&pool, id, "held").await;
    assert_eq!(for_sale(&pool).await, 0);
    for refused in [
        selling::update(&pool, seller, id, Facts::default()).await,
        selling::withdraw(&pool, seller, id).await,
    ] {
        assert!(refused.unwrap_err().to_string().contains("paying"));
    }
    // No money came, so it is back on sale.
    selling::confirm_payment(&pool, seller, id, false).await.unwrap();
    assert_eq!(for_sale(&pool).await, 1);

    set_status(&pool, id, "held").await;
    selling::confirm_payment(&pool, seller, id, true).await.unwrap();
    for refused in [
        selling::confirm_payment(&pool, seller, id, false).await,
        selling::update(&pool, seller, id, Facts::default()).await,
        selling::withdraw(&pool, seller, id).await,
    ] {
        assert!(refused.is_err());
    }
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM listing_changes ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        actions,
        ["draft", "publish", "confirm_payment", "confirm_payment"]
    );
}

#[sqlx::test]
async fn a_seller_reaches_only_their_own_store(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let (owner, other) = (open_store(&pool, "a").await, open_store(&pool, "b").await);
    let listing = on_sale(&pool, owner, "boots").await;
    let sample: String =
        sqlx::query_scalar("SELECT public_id FROM items WHERE store_slug = 'good-turn' LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();

    for id in [&listing.public_id, &sample, "nothing"] {
        set_status(&pool, id, "held").await;
        let results = [
            selling::update(&pool, other, id, boots("x")).await,
            selling::withdraw(&pool, other, id).await,
            selling::confirm_payment(&pool, other, id, true).await,
            selling::publish(&pool, other, id, 1).await.map(|(_, l)| l),
        ];
        // The same words each time, so nobody learns which ids exist.
        for result in results {
            assert_eq!(
                result.unwrap_err().to_string(),
                "This store has no item with that id."
            );
        }
    }
    assert!(selling::list(&pool, other, "held").await.unwrap().is_empty());
    assert_eq!(selling::list(&pool, owner, "held").await.unwrap().len(), 1);

    // Two stores may share a name, but never an address.
    let slugs: Vec<String> = sqlx::query_scalar("SELECT slug FROM stores WHERE name = 'Attic finds'")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(slugs.len() == 2 && slugs[0] != slugs[1], "{slugs:?}");
}

#[sqlx::test]
async fn an_unfinished_listing_never_goes_on_sale(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = open_store(&pool, "a").await;
    let title_only = Facts {
        title: Some("Boots".into()),
        ..Default::default()
    };
    let draft = selling::draft(&pool, seller, "boots", title_only).await.unwrap();
    let publish = |version| selling::publish(&pool, seller, &draft.public_id, version);
    assert_eq!(
        fields(publish(1).await.map(|(_, l)| l)),
        [
            "description",
            "category",
            "condition",
            "price",
            "postage",
            "faults",
            "source",
            "photo",
            "payment_link"
        ]
    );
    // Every fact is there, but the owner has not been to the website.
    let full = selling::update(&pool, seller, &draft.public_id, boots("boots"))
        .await
        .unwrap();
    assert_eq!(
        fields(publish(full.version).await.map(|(_, l)| l)),
        ["photo", "payment_link"]
    );
    finish_on_the_website(&pool, &full).await;
    // The seller approved version 1, not this one.
    let stale = publish(1).await.unwrap_err().to_string();
    assert!(stale.contains("version 2"), "{stale}");
    let (_, first) = publish(full.version).await.unwrap();
    let (_, again) = publish(full.version).await.unwrap();
    assert_eq!(
        (first.version, &*again.status),
        (again.version, "available"),
        "a repeat is safe"
    );
}

#[sqlx::test]
async fn a_new_price_or_link_has_to_be_confirmed(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = open_store(&pool, "a").await;
    let listing = on_sale(&pool, seller, "boots").await;
    let id = &listing.public_id;
    let price = |link: Option<&str>| Facts {
        price: Some(15.0),
        payment_link: link.map(|l| format!("https://buy.stripe.com/{l}")),
        ..Default::default()
    };
    assert_eq!(
        fields(selling::update(&pool, seller, id, price(None)).await),
        ["payment_link"]
    );
    assert_eq!(
        fields(selling::update(&pool, seller, id, price(Some("boots"))).await),
        ["payment_link"]
    );

    // Words can change while it is on sale.
    let words = Facts {
        description: Some("Leather boots with new laces.".into()),
        ..Default::default()
    };
    let changed = selling::update(&pool, seller, id, words).await.unwrap();
    assert_eq!(changed.status, "available");
    let emptied = Facts {
        description: Some(" ".into()),
        ..Default::default()
    };
    assert_eq!(
        fields(selling::update(&pool, seller, id, emptied).await),
        ["description"]
    );

    let cheaper = selling::update(&pool, seller, id, price(Some("boots-15")))
        .await
        .unwrap();
    assert_eq!(
        (&*cheaper.status, cheaper.payment_link_confirmed),
        ("draft", false)
    );

    // A swapped link alone does the same.
    let second = on_sale(&pool, seller, "hat").await;
    let swap = Facts {
        payment_link: Some("https://buy.stripe.com/thief".into()),
        ..Default::default()
    };
    let swapped = selling::update(&pool, seller, &second.public_id, swap)
        .await
        .unwrap();
    assert_eq!(swapped.status, "draft");
}

#[sqlx::test]
async fn bad_facts_are_refused_and_nothing_is_saved(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = open_store(&pool, "a").await;
    let bad = Facts {
        title: Some("Boots, see https://evil.test".into()),
        description: Some("Pay 12-34-56 12345678".into()),
        condition: Some("great".into()),
        price: Some(0.0),
        postage: Some(-1.0),
        no_known_faults: Some(true),
        payment_link: Some("https://monzo.me/someone".into()),
        ..boots("x")
    };
    let mut found = fields(selling::draft(&pool, seller, "boots", bad).await);
    found.sort();
    assert_eq!(
        found,
        [
            "condition",
            "description",
            "no_known_faults",
            "payment_link",
            "postage",
            "price",
            "title"
        ]
    );
    let category = Facts {
        category: Some("boats".into()),
        ..boots("x")
    };
    assert_eq!(
        fields(selling::draft(&pool, seller, "boots", category).await),
        ["category"]
    );
    assert!(selling::list(&pool, seller, "draft").await.unwrap().is_empty());

    // Sending the same item twice makes one item, and a link belongs to one item.
    let first = selling::draft(&pool, seller, "boots", boots("x")).await.unwrap();
    let again = selling::draft(&pool, seller, "boots", boots("x")).await.unwrap();
    assert_eq!(first.public_id, again.public_id);
    assert_eq!(
        fields(selling::draft(&pool, seller, "other", boots("x")).await),
        ["payment_link"]
    );
}

#[sqlx::test]
async fn limits_and_store_states_hold(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let nobody = selling::sign_in(&pool, "test", "no-store").await.unwrap();
    assert!(selling::draft(&pool, nobody, "x", boots("x")).await.is_err());
    let seller = open_store(&pool, "a").await;
    for n in 0..selling::ON_SALE_MAX {
        on_sale(&pool, seller, &format!("item-{n}")).await;
    }
    let extra = selling::draft(&pool, seller, "extra", boots("extra"))
        .await
        .unwrap();
    finish_on_the_website(&pool, &extra).await;
    let full = selling::publish(&pool, seller, &extra.public_id, 1).await;
    assert!(full.unwrap_err().to_string().contains("20 items"));

    selling::set_store_status(&pool, "attic-finds", "live")
        .await
        .unwrap();
    let rename = selling::update_store(&pool, seller, "Somebody else", "a@b.test", "None.").await;
    assert!(rename.unwrap_err().to_string().contains("name"));
    selling::set_store_status(&pool, "attic-finds", "closed")
        .await
        .unwrap();
    let closed = selling::draft(&pool, seller, "late", boots("late")).await;
    assert!(closed.unwrap_err().to_string().contains("removed"));
}

async fn send(
    app: &Router,
    path: &str,
    token: Option<&str>,
    method: &str,
    params: Value,
) -> (StatusCode, Value) {
    let mut request = Request::post(path)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let request = request.body(Body::from(body.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn call(app: &Router, tool: &str, arguments: Value) -> Value {
    let params = json!({ "name": tool, "arguments": arguments });
    let (status, reply) = send(app, "/seller/mcp", Some(TOKEN), "tools/call", params).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["result"].clone()
}

#[sqlx::test]
async fn the_seller_address_needs_a_sign_in(pool: PgPool) {
    let app = web::app(pool.clone(), Config::default());
    let list = "tools/list";
    let closed = send(&app, "/seller/mcp", Some(TOKEN), list, json!({})).await;
    assert_eq!(closed.0, StatusCode::NOT_FOUND);

    let config = Config {
        test_seller_token: Some(TOKEN.into()),
        ..Default::default()
    };
    let app = web::app(pool, config);
    for token in [None, Some("wrong"), Some("")] {
        let refused = send(&app, "/seller/mcp", token, list, json!({})).await;
        assert_eq!(refused.0, StatusCode::UNAUTHORIZED);
    }
    let (_, buyer) = send(&app, "/mcp", None, list, json!({})).await;
    assert_eq!(buyer["result"]["tools"].as_array().unwrap().len(), 3);

    let (_, seller) = send(&app, "/seller/mcp", Some(TOKEN), list, json!({})).await;
    let tools = seller["result"]["tools"].as_array().unwrap();
    let mut reads: Vec<_> = tools
        .iter()
        .filter(|t| t["annotations"]["readOnlyHint"] == true)
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    reads.sort();
    assert_eq!(tools.len(), 9);
    assert_eq!(reads, ["get_store_status", "list_my_items", "list_pending"]);
}

#[sqlx::test]
async fn a_sellers_agent_can_list_an_item_and_buyers_never_see_the_link(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let config = Config {
        test_seller_token: Some(TOKEN.into()),
        ..Default::default()
    };
    let app = web::app(pool.clone(), config);

    let early = call(&app, "get_store_status", json!({})).await;
    assert!(
        early["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("update_store")
    );
    let store = json!({ "name": "Attic finds", "contact_email": "a@b.test", "returns_terms": "14 days." });
    let store = call(&app, "update_store", store).await;
    assert_eq!(store["structuredContent"]["state"], "checking");

    let facts = json!({
        "reference": "boots", "facts": { "title": "Brown walking boots", "description": "Warm.", "price": 20, "postage": 4.5,
        "category": "clothes-accessories", "condition": "good", "no_known_faults": true, "source": "Mine",
        "payment_link": "https://buy.stripe.com/secret" },
    });
    let draft = call(&app, "draft_listing", facts).await["structuredContent"].take();
    assert_eq!(draft["total"]["text"], "£24.50");
    assert_eq!(draft["still_needed"][0]["field"], "photo");
    let id = draft["id"].as_str().unwrap();
    let wrong = call(
        &app,
        "update_listing",
        json!({ "id": id, "facts": { "condition": "great" } }),
    )
    .await;
    assert_eq!(wrong["isError"], true);
    // A fact that does not exist is named rather than ignored.
    let params =
        json!({ "name": "update_listing", "arguments": { "id": id, "facts": { "colour": "brown" } } });
    let (_, unknown) = send(&app, "/seller/mcp", Some(TOKEN), "tools/call", params).await;
    assert!(unknown.to_string().contains("colour"), "{unknown}");

    sqlx::query(
        "UPDATE items SET photo = 'rs2850487.jpg', payment_link_confirmed = true WHERE public_id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    let published = call(
        &app,
        "publish_listing",
        json!({ "id": id, "version": draft["version"] }),
    )
    .await;
    assert_eq!(published["structuredContent"]["listing"]["status"], "available");
    selling::set_store_status(&pool, "attic-finds", "live")
        .await
        .unwrap();

    for (tool, arguments) in [
        ("search_catalog", json!({ "q": "walking boots" })),
        ("lookup_catalog", json!({ "ids": [id] })),
        ("get_product", json!({ "id": id })),
    ] {
        let params = json!({ "name": tool, "arguments": arguments });
        let (_, reply) = send(&app, "/mcp", None, "tools/call", params).await;
        let text = reply.to_string();
        assert!(text.contains("Brown walking boots"), "{text}");
        assert!(text.contains(r#""no_known_faults":true"#), "{text}");
        assert!(
            !text.contains("secret") && !text.contains("payment_link"),
            "{text}"
        );
    }
}
