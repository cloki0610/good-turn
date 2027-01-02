//! Calls the agent tools over HTTP, the way an agent does.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use good_turn::{config::Config, seed, web};
use serde_json::{Value, json};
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

async fn send(app: &Router, host: &str, origin: Option<&str>, body: String) -> (StatusCode, String) {
    let mut request = Request::post("/mcp")
        .header("host", host)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25");
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn rpc(app: &Router, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let (status, text) = send(app, "shop.test", None, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

async fn call(app: &Router, tool: &str, arguments: Value) -> Value {
    let reply = rpc(app, "tools/call", json!({ "name": tool, "arguments": arguments })).await;
    assert!(reply["error"].is_null(), "{reply}");
    reply["result"].clone()
}

/// The words of a tool error, which the agent reads to put its call right.
async fn refusal(app: &Router, tool: &str, arguments: Value) -> String {
    let result = call(app, tool, arguments).await;
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

#[sqlx::test]
async fn there_are_three_tools_and_they_only_read(pool: PgPool) {
    let app = shop(&pool).await;
    let listed = rpc(&app, "tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["get_product", "lookup_catalog", "search_catalog"]);
    for tool in tools {
        let hints = &tool["annotations"];
        assert_eq!(
            (&hints["readOnlyHint"], &hints["destructiveHint"]),
            (&true.into(), &false.into())
        );
        assert_eq!(hints["openWorldHint"], false);
        assert_eq!(tool["outputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
}

#[sqlx::test]
async fn an_agent_can_search_compare_and_read(pool: PgPool) {
    let app = shop(&pool).await;
    let found = call(
        &app,
        "search_catalog",
        json!({ "q": "shoes", "size": ["UK 6"], "max_total": 50 }),
    )
    .await;
    let found = &found["structuredContent"];
    assert_eq!(found["pagination"]["total_items"], 1);
    let shoes = &found["items"][0];
    assert_eq!(shoes["total"]["text"], "£49.50");
    assert!(shoes["seller_text"].get("description").is_none());

    let all = call(&app, "search_catalog", json!({})).await;
    let all = &all["structuredContent"];
    assert_eq!(
        (&all["pagination"]["per_page"], &all["pagination"]["next_page"]),
        (&10.into(), &2.into())
    );

    // In the order asked, with the ids that lead nowhere named.
    let (first, second) = (all["items"][4]["id"].clone(), all["items"][1]["id"].clone());
    let compared = call(&app, "lookup_catalog", json!({ "ids": [first, "gone", second] })).await;
    let compared = &compared["structuredContent"];
    assert_eq!(
        (&compared["items"][0]["id"], &compared["items"][1]["id"]),
        (&first, &second)
    );
    assert_eq!(compared["not_found"], json!(["gone"]));

    let item = call(&app, "get_product", json!({ "id": shoes["id"] })).await;
    assert!(item["structuredContent"]["seller_text"]["description"].is_string());
}

#[sqlx::test]
async fn agents_and_the_api_get_the_same_answer(pool: PgPool) {
    let app = shop(&pool).await;
    let request = Request::get("/api/items?q=keybord&per_page=10")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let mut api: Value = serde_json::from_slice(&body).unwrap();
    let mut agent = call(&app, "search_catalog", json!({ "q": "keybord" })).await["structuredContent"].take();
    for answer in [&mut api, &mut agent] {
        assert_eq!(answer["match"], "similar");
        for item in answer["items"].as_array_mut().unwrap() {
            item["availability"]["checked_at"].take();
        }
    }
    assert_eq!(api, agent);
}

#[sqlx::test]
async fn mistakes_are_explained_to_the_agent(pool: PgPool) {
    let app = shop(&pool).await;
    for (arguments, field) in [
        (json!({ "sort": "cheapest" }), "sort: "),
        (json!({ "category": ["boats"] }), "category: "),
        (json!({ "max_price": -1 }), "max_price: "),
        (json!({ "max_price": 1e300 }), "max_price: "),
        (json!({ "page": 0 }), "page: "),
        (json!({ "q": "a\u{0}b" }), "q: "),
    ] {
        let text = refusal(&app, "search_catalog", arguments).await;
        assert!(text.contains(field), "{text}");
    }
    assert!(
        refusal(&app, "get_product", json!({ "id": "' OR 1=1" }))
            .await
            .contains("no item")
    );
    assert!(
        refusal(&app, "lookup_catalog", json!({ "ids": [] }))
            .await
            .contains("1 to 20")
    );
    assert!(
        refusal(&app, "lookup_catalog", json!({ "ids": vec!["a"; 21] }))
            .await
            .contains("1 to 20")
    );

    // A filter that does not exist is named rather than ignored.
    let params = json!({ "name": "search_catalog", "arguments": { "colour": "red" } });
    assert!(
        rpc(&app, "tools/call", params)
            .await
            .to_string()
            .contains("colour")
    );
}

#[sqlx::test]
async fn sold_items_can_be_looked_up_but_not_found(pool: PgPool) {
    let app = shop(&pool).await;
    let sofa = call(&app, "search_catalog", json!({ "q": "sofa" })).await;
    let id = sofa["structuredContent"]["items"][0]["id"].clone();
    sqlx::query("UPDATE items SET status = 'sold' WHERE sku = 'rs1866149'")
        .execute(&pool)
        .await
        .unwrap();
    let found = call(&app, "search_catalog", json!({ "q": "sofa" })).await;
    assert_eq!(found["structuredContent"]["pagination"]["total_items"], 0);
    let compared = call(&app, "lookup_catalog", json!({ "ids": [id] })).await;
    assert_eq!(
        compared["structuredContent"]["items"][0]["availability"]["status"],
        "sold"
    );
}

#[sqlx::test]
async fn other_hosts_websites_and_huge_requests_are_refused(pool: PgPool) {
    let app = shop(&pool).await;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    assert_eq!(
        send(&app, "shop.test", None, list.clone()).await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(&app, "evil.test", None, list.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&app, "shop.test", Some("https://evil.test"), list).await.0,
        StatusCode::FORBIDDEN
    );
    let huge = json!({ "jsonrpc": "2.0", "id": 1, "method": "x".repeat(70_000) }).to_string();
    assert_eq!(
        send(&app, "shop.test", None, huge).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}
