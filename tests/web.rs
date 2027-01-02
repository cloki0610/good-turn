use std::net::{IpAddr, SocketAddr};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode},
};
use good_turn::{config::Config, seed, web};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

async fn shop(pool: &PgPool) -> Router {
    seed::sample_stock(pool).await.unwrap();
    web::app(
        pool.clone(),
        Config {
            public_url: "https://shop.test".into(),
            ..Default::default()
        },
    )
}

async fn get(app: &Router, path: &str) -> (StatusCode, HeaderMap, String) {
    get_from(app, path, "192.0.2.1").await
}

async fn get_from(app: &Router, path: &str, ip: &str) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::get(path).body(Body::empty()).unwrap();
    let peer = SocketAddr::new(ip.parse::<IpAddr>().unwrap(), 5000);
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, 1 << 20).await.unwrap();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

async fn json(app: &Router, path: &str) -> (StatusCode, Value) {
    let (status, _, body) = get(app, path).await;
    (
        status,
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{path}: {e}: {body}")),
    )
}

#[sqlx::test]
async fn the_api_keeps_seller_text_apart_and_ids_private(pool: PgPool) {
    let app = shop(&pool).await;
    let (status, found) = json(&app, "/api/items?q=earphones").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            found["match"].as_str(),
            found["pagination"]["total_items"].as_i64()
        ),
        (Some("all_words"), Some(1))
    );
    let item = &found["items"][0];
    assert_eq!(
        (&item["price"]["text"], &item["price"]["currency"]),
        (&"£15.00".into(), &"GBP".into())
    );
    assert_eq!(item["condition"], Value::Null);
    assert_eq!(item["availability"]["status"], "available");
    assert_eq!(
        item["seller_text"]["faults"][0],
        "Doesn't work with the owner's new phone"
    );
    assert!(item.get("title").is_none() && item.get("sku").is_none());

    let id = item["id"].as_str().unwrap();
    assert_eq!(id.len(), 12);
    let photo = item["photo_url"].as_str().unwrap();
    assert_eq!(photo, "https://shop.test/photos/rs3921864.jpg");
    let (status, headers, _) = get(&app, "/photos/rs3921864.jpg").await;
    assert_eq!(
        (status, &headers["content-type"]),
        (StatusCode::OK, &"image/jpeg".parse().unwrap())
    );
    let (status, full) = json(&app, &format!("/api/items/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        full["seller_text"]["description"]
            .as_str()
            .unwrap()
            .contains("check they suit yours")
    );
}

#[sqlx::test]
async fn bad_searches_are_explained_and_never_a_server_error(pool: PgPool) {
    let app = shop(&pool).await;
    for (query, field) in [
        ("sort=sideways", "sort"),
        ("min_price=cheap", "min_price"),
        ("category=boats", "category"),
        ("q=%00", "q"),
        ("colour=red", "colour"),
        ("page=99999999999", "page"),
    ] {
        let (status, body) = json(&app, &format!("/api/items?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(body["error"]["problems"][0]["field"], field);
    }
    // Bytes that are not UTF-8.
    assert_eq!(get(&app, "/api/items?q=%ff%fe").await.0, StatusCode::OK);
    for id in ["1", "000000000000", "%27%20OR%201=1", "zzzzzzzzzzzz"] {
        assert_eq!(
            json(&app, &format!("/api/items/{id}")).await.0,
            StatusCode::NOT_FOUND,
            "{id}"
        );
        assert_eq!(
            get(&app, &format!("/items/{id}")).await.0,
            StatusCode::NOT_FOUND,
            "{id}"
        );
    }
}

#[sqlx::test]
async fn every_answer_is_json(pool: PgPool) {
    let app = shop(&pool).await;
    for path in ["/", "/shop", "/api", "/api/items/"] {
        let (status, body) = json(&app, path).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (StatusCode::NOT_FOUND, &"not_found".into()),
            "{path}"
        );
    }
    let response = app
        .oneshot(Request::post("/api/items").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
        "wrong_method"
    );
}

#[sqlx::test]
async fn hidden_characters_never_leave_the_service(pool: PgPool) {
    let app = shop(&pool).await;
    sqlx::query("UPDATE items SET faults = ARRAY[E'Torn\\u200B\\u202E seat'] WHERE sku = 'rs1866149'")
        .execute(&pool)
        .await
        .unwrap();
    let (_, found) = json(&app, "/api/items?q=sofa").await;
    assert_eq!(found["items"][0]["seller_text"]["faults"][0], "Torn seat");
}

#[sqlx::test]
async fn only_listed_websites_can_read_the_api_in_a_browser(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let allowed_origins = vec!["https://front.test".parse().unwrap()];
    let app = web::app(
        pool,
        Config {
            allowed_origins,
            rate_limit_per_minute: 2,
            ..Default::default()
        },
    );
    let ask = async |origin: &str| {
        let request = Request::get("/api/items")
            .header("origin", origin)
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    };
    let allowed = "access-control-allow-origin";
    assert_eq!(
        ask("https://front.test").await.headers()[allowed],
        "https://front.test"
    );
    assert!(!ask("https://other.test").await.headers().contains_key(allowed));
    // The front end can also read that it is over the limit, and for how long.
    let limited = ask("https://front.test").await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers()[allowed], "https://front.test");
    assert_eq!(limited.headers()["access-control-expose-headers"], "retry-after");
}

#[sqlx::test]
async fn one_address_cannot_use_up_the_service(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let app = web::app(
        pool,
        Config {
            rate_limit_per_minute: 2,
            ..Default::default()
        },
    );
    for path in ["/api/items", "/api/items?q=shoes"] {
        assert_eq!(get(&app, path).await.0, StatusCode::OK);
    }
    let (status, headers, body) = get(&app, "/api/items").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after") && body.contains("too_many_requests"));
    assert_eq!(get_from(&app, "/api/items", "192.0.2.2").await.0, StatusCode::OK);
    // Photos do not count.
    assert_eq!(get(&app, "/photos/rs3921864.jpg").await.0, StatusCode::OK);
}

#[sqlx::test]
async fn postage_is_shown_and_never_guessed(pool: PgPool) {
    let app = shop(&pool).await;
    let (_, found) = json(&app, "/api/items?q=earphones").await;
    let item = &found["items"][0];
    assert_eq!(
        (&item["postage"]["text"], &item["total"]["text"]),
        (&"£3.00".into(), &"£18.00".into())
    );

    // Not set is null, which is not the same as free.
    let (_, found) = json(&app, "/api/items?q=sofa").await;
    let sofa = &found["items"][0];
    assert!(sofa.as_object().unwrap().contains_key("postage"));
    assert_eq!((&sofa["postage"], &sofa["total"]), (&Value::Null, &Value::Null));
    let (_, found) = json(&app, "/api/items?q=swabs").await;
    assert_eq!(found["items"][0]["postage"]["amount_minor"], 0);
}

#[sqlx::test]
async fn pages_can_be_followed_to_the_end(pool: PgPool) {
    let app = shop(&pool).await;
    let (mut next, mut seen) = (Some(1), Vec::new());
    while let Some(page) = next {
        let (_, found) = json(&app, &format!("/api/items?per_page=4&page={page}")).await;
        let paging = &found["pagination"];
        assert_eq!(
            (&paging["total_items"], &paging["total_pages"]),
            (&15.into(), &4.into())
        );
        assert_eq!(paging["previous_page"].as_u64(), (page > 1).then(|| page - 1));
        seen.extend(
            found["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["id"].to_string()),
        );
        next = paging["next_page"].as_u64();
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 15);

    // Past the end leads back to the last page, and an empty search leads nowhere.
    let (_, found) = json(&app, "/api/items?per_page=4&page=9").await;
    assert_eq!(
        (
            &found["pagination"]["next_page"],
            &found["pagination"]["previous_page"]
        ),
        (&Value::Null, &4.into())
    );
    let (_, found) = json(&app, "/api/items?q=zzzzqqqq&page=2").await;
    assert_eq!(found["pagination"]["previous_page"], Value::Null);
}
