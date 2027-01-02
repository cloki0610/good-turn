//! The way a seller and their AI app sign in, with a stand-in for Google on this computer.

use std::collections::HashMap;

use axum::{
    Form, Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
    routing::{get, post},
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use good_turn::{
    accounts::{challenge, google::Google},
    config::Config,
    seed, selling, web,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use url::{Url, form_urlencoded};

const VERIFIER: &str = "a-verifier-that-only-the-app-knows-0123456789";
const CALLBACK: &str = "http://localhost:4321/callback";

/// Google's answer to a code. In these tests a code is the account's id and the nonce, with a dot between.
async fn google_tokens(Form(form): Form<HashMap<String, String>>) -> Result<Json<Value>, StatusCode> {
    let (sub, nonce) = form["code"].split_once('.').ok_or(StatusCode::BAD_REQUEST)?;
    if form["client_secret"] != "google-knows-this" || form["code_verifier"].is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let claims = json!({ "iss": "https://accounts.google.com", "aud": form["client_id"], "sub": sub,
                         "nonce": nonce, "exp": 4_000_000_000_i64 });
    let token = format!("h.{}.s", BASE64_URL_SAFE_NO_PAD.encode(claims.to_string()));
    Ok(Json(json!({ "id_token": token, "access_token": "never kept" })))
}

struct World {
    app: Router,
    /// The AI app's id, which is the address of its document.
    client_id: String,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Reply {
    fn location(&self) -> Url {
        let to = self.headers[header::LOCATION].to_str().unwrap();
        Url::options()
            .base_url(Some(&"http://localhost:3000".parse().unwrap()))
            .parse(to)
            .unwrap()
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn encode(fields: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

/// A browser that keeps its cookies.
#[derive(Default)]
struct Browser(HashMap<String, String>);

impl Browser {
    async fn send(&mut self, world: &World, request: axum::http::request::Builder, body: String) -> Reply {
        let cookies: Vec<_> = self.0.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let request = request
            .header("host", "localhost")
            .header(header::COOKIE, cookies.join("; "));
        let response = world
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        for cookie in response.headers().get_all(header::SET_COOKIE) {
            let cookie = cookie.to_str().unwrap();
            assert!(cookie.contains("; HttpOnly; SameSite=Lax"), "{cookie}");
            let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
            self.0.insert(name.into(), value.into());
        }
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, 1 << 20).await.unwrap();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    async fn get(&mut self, world: &World, path: &str) -> Reply {
        self.send(world, Request::get(path), String::new()).await
    }

    async fn post(&mut self, world: &World, path: &str, fields: &[(&str, &str)]) -> Reply {
        let request = Request::post(path).header("content-type", "application/x-www-form-urlencoded");
        self.send(world, request, encode(fields)).await
    }

    /// Opens a page, signing in at Google on the way.
    async fn sign_in(&mut self, world: &World, path: &str, account: &str) -> Reply {
        let google = self.get(world, path).await.location();
        assert_eq!(google.path(), "/google/authorize");
        assert_eq!(param(&google, "scope").unwrap(), "openid");
        let code = format!("{account}.{}", param(&google, "nonce").unwrap());
        let query = encode(&[("code", &code), ("state", &param(&google, "state").unwrap())]);
        let back = self.get(world, &format!("/seller/sign-in/google?{query}")).await;
        assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.body);
        let next = back.headers[header::LOCATION].to_str().unwrap().to_owned();
        assert_eq!(next, path);
        self.get(world, &next).await
    }
}

fn form_key(page: &Reply) -> String {
    let start = page.body.find(r#"name="form_key" value=""#).expect(&page.body) + 23;
    page.body[start..].split('"').next().unwrap().to_owned()
}

async fn world(pool: &PgPool) -> World {
    seed::sample_stock(pool).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let client_id = format!("{here}/app.json");
    let document = json!({ "client_id": client_id, "client_name": "Test <b>app</b>",
                           "redirect_uris": ["http://localhost/callback"] });
    let liar = json!({ "client_id": "https://claude.ai/x", "client_name": "Claude",
                       "redirect_uris": ["http://localhost/callback"] });
    let outside = Router::new()
        .route("/app.json", get(async || Json(document)))
        .route("/liar.json", get(async || Json(liar)))
        .route("/google/token", post(google_tokens));
    tokio::spawn(async { axum::serve(listener, outside).await.unwrap() });
    let google = Google {
        authorize_url: format!("{here}/google/authorize"),
        token_url: format!("{here}/google/token"),
        ..Google::new("us".into(), "google-knows-this".into())
    };
    let config = Config {
        google: Some(google),
        ai_apps: vec!["localhost".into()],
        ..Default::default()
    };
    World {
        app: web::app(pool.clone(), config),
        client_id,
    }
}

impl World {
    fn ask(&self) -> Vec<(&'static str, String)> {
        vec![
            ("client_id", self.client_id.clone()),
            ("redirect_uri", CALLBACK.into()),
            ("response_type", "code".into()),
            ("code_challenge", challenge(VERIFIER)),
            ("code_challenge_method", "S256".into()),
            ("state", "the-apps-state".into()),
            ("resource", "http://localhost:3000/seller/mcp".into()),
        ]
    }

    fn ask_with(&self, name: &str, value: &str) -> String {
        let mut fields = self.ask();
        fields.iter_mut().find(|(key, _)| *key == name).unwrap().1 = value.into();
        path(&fields)
    }

    /// Signs in, allows the app, and returns the code the app receives.
    async fn allow(&self, browser: &mut Browser, account: &str) -> String {
        let fields = self.ask();
        let page = browser.sign_in(self, &path(&fields), account).await;
        let key = form_key(&page);
        let mut form: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        form.extend([("form_key", key.as_str()), ("answer", "allow")]);
        let back = browser.post(self, "/oauth/authorize", &form).await;
        assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.body);
        let to = back.location();
        assert!(to.as_str().starts_with(CALLBACK), "{to}");
        assert_eq!(param(&to, "state").unwrap(), "the-apps-state");
        assert_eq!(param(&to, "iss").unwrap(), "http://localhost:3000");
        param(&to, "code").unwrap()
    }

    async fn token(&self, fields: &[(&str, &str)]) -> Reply {
        Browser::default().post(self, "/oauth/token", fields).await
    }

    async fn redeem(&self, code: &str) -> Reply {
        self.token(&[
            ("grant_type", "authorization_code"),
            ("client_id", &self.client_id),
            ("code", code),
            ("code_verifier", VERIFIER),
            ("redirect_uri", CALLBACK),
        ])
        .await
    }

    async fn refresh(&self, token: &str) -> Reply {
        let id = self.client_id.as_str();
        self.token(&[
            ("grant_type", "refresh_token"),
            ("client_id", id),
            ("refresh_token", token),
        ])
        .await
    }

    async fn call(&self, access: &str, tool: &str, arguments: Value) -> Reply {
        let request = Request::post("/seller/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25")
            .header(header::AUTHORIZATION, format!("Bearer {access}"));
        let params = json!({ "name": tool, "arguments": arguments });
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        Browser::default().send(self, request, body.to_string()).await
    }
}

fn path(fields: &[(&str, String)]) -> String {
    let fields: Vec<_> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
    format!("/oauth/authorize?{}", encode(&fields))
}

#[sqlx::test]
async fn an_app_can_find_its_way_in(pool: PgPool) {
    let world = world(&pool).await;
    let refused = world.call("nonsense", "get_store_status", json!({})).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    let hint = refused.headers[header::WWW_AUTHENTICATE].to_str().unwrap();
    let address = hint.split('"').nth(1).unwrap();
    let mut browser = Browser::default();
    let resource = browser
        .get(&world, Url::parse(address).unwrap().path())
        .await
        .json();
    assert_eq!(resource["resource"], "http://localhost:3000/seller/mcp");
    let server = browser
        .get(&world, "/.well-known/oauth-authorization-server")
        .await
        .json();
    assert_eq!(server["issuer"], resource["authorization_servers"][0]);
    // Claude needs both of these to use its own document.
    assert_eq!(server["client_id_metadata_document_supported"], true);
    assert_eq!(server["token_endpoint_auth_methods_supported"], json!(["none"]));
}

#[sqlx::test]
async fn a_seller_lets_an_app_in_and_takes_it_away(pool: PgPool) {
    let world = world(&pool).await;
    let mut browser = Browser::default();
    let code = world.allow(&mut browser, "seller-1").await;
    let tokens = world.redeem(&code).await;
    assert_eq!(tokens.headers[header::CACHE_CONTROL], "no-store");
    let access = tokens.json()["access_token"].as_str().unwrap().to_owned();
    let store = json!({ "name": "Attic finds", "contact_email": "a@b.test", "returns_terms": "14 days." });
    let made = world.call(&access, "update_store", store).await;
    assert!(made.body.contains("Attic finds"), "{}", made.body);

    // Someone else at Google is someone else here.
    let mut other = Browser::default();
    let theirs = world.allow(&mut other, "seller-2").await;
    let theirs = world.redeem(&theirs).await.json()["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let empty = world.call(&theirs, "get_store_status", json!({})).await;
    assert!(empty.body.contains("no store yet"), "{}", empty.body);

    // The same person in a new browser still has their store.
    let mut phone = Browser::default();
    let page = phone.sign_in(&world, "/seller", "seller-1").await;
    assert!(
        page.body.contains("Test &lt;b&gt;app&lt;&#x2f;b&gt;"),
        "{}",
        page.body
    );
    let id: i64 = sqlx::query_scalar("SELECT min(id) FROM app_access")
        .fetch_one(&pool)
        .await
        .unwrap();
    let remove = format!("/seller/apps/{id}/remove");

    // Another seller's button, and a form from another site, do nothing.
    let their_page = other.get(&world, "/seller").await;
    other
        .post(&world, &remove, &[("form_key", &form_key(&their_page))])
        .await;
    let forged = phone.post(&world, &remove, &[("form_key", "guess")]).await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    assert_eq!(
        world.call(&access, "get_store_status", json!({})).await.status,
        StatusCode::OK
    );

    phone
        .post(&world, &remove, &[("form_key", &form_key(&page))])
        .await;
    let gone = world.call(&access, "get_store_status", json!({})).await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);

    phone
        .post(&world, "/seller/sign-out", &[("form_key", &form_key(&page))])
        .await;
    assert_eq!(
        phone.get(&world, "/seller").await.location().path(),
        "/google/authorize"
    );
}

#[sqlx::test]
async fn codes_and_tokens_work_once_and_only_for_their_app(pool: PgPool) {
    let world = world(&pool).await;
    let mut browser = Browser::default();
    let refused = |reply: Reply| {
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        reply.json()["error"].as_str().unwrap().to_owned()
    };
    let code = world.allow(&mut browser, "a").await;
    let good = [
        ("grant_type", "authorization_code"),
        ("client_id", world.client_id.as_str()),
        ("code", code.as_str()),
        ("code_verifier", VERIFIER),
        ("redirect_uri", CALLBACK),
    ];
    for (name, value, error) in [
        ("grant_type", "password", "unsupported_grant_type"),
        ("client_id", "https://claude.ai/x", "invalid_grant"),
        ("code", "guess", "invalid_grant"),
        ("code_verifier", "guess", "invalid_grant"),
        ("redirect_uri", "http://localhost:1/callback", "invalid_grant"),
    ] {
        let mut bad = good;
        bad.iter_mut().find(|(key, _)| *key == name).unwrap().1 = value;
        assert_eq!(refused(world.token(&bad).await), error, "{name}");
    }
    let elsewhere = [&good[..], &[("resource", "https://other.test/mcp")]].concat();
    assert_eq!(refused(world.token(&elsewhere).await), "invalid_target");

    let first = world.redeem(&code).await.json();
    let second = world
        .refresh(first["refresh_token"].as_str().unwrap())
        .await
        .json();
    let access = second["access_token"].as_str().unwrap();
    let old = first["access_token"].as_str().unwrap();
    assert_eq!(
        world.call(access, "get_store_status", json!({})).await.status,
        StatusCode::OK
    );
    assert_eq!(
        world.call(old, "get_store_status", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );

    // A spent refresh token means that somebody has a copy, so the app has to ask the seller again.
    let spent = world.refresh(first["refresh_token"].as_str().unwrap()).await;
    assert_eq!(refused(spent), "invalid_grant");
    assert_eq!(
        world.call(access, "get_store_status", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );

    // The same goes for a code used twice.
    let code = world.allow(&mut Browser::default(), "a").await;
    let access = world.redeem(&code).await.json()["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(refused(world.redeem(&code).await), "invalid_grant");
    assert_eq!(
        world.call(&access, "get_store_status", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );

    let late = world.allow(&mut Browser::default(), "a").await;
    sqlx::query("UPDATE app_access SET code_expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(refused(world.redeem(&late).await), "invalid_grant");
}

#[sqlx::test]
async fn nobody_is_sent_to_a_strange_address(pool: PgPool) {
    let world = world(&pool).await;
    let mut browser = Browser::default();
    let liar = world.client_id.replace("app.json", "liar.json");
    for (name, value) in [
        ("client_id", "https://evil.test/app.json"),
        ("client_id", liar.as_str()),
        ("redirect_uri", "https://evil.test/callback"),
        ("redirect_uri", "http://localhost:4321/other"),
    ] {
        let page = browser.get(&world, &world.ask_with(name, value)).await;
        assert_eq!(page.status, StatusCode::BAD_REQUEST, "{value}");
        assert!(page.headers.get(header::LOCATION).is_none());
    }
    // The app is known, so it hears what was wrong.
    for (name, value, error) in [
        ("response_type", "token", "unsupported_response_type"),
        ("code_challenge_method", "plain", "invalid_request"),
        ("code_challenge", "", "invalid_request"),
        ("resource", "https://other.test/mcp", "invalid_target"),
    ] {
        let to = browser.get(&world, &world.ask_with(name, value)).await.location();
        assert!(to.as_str().starts_with(CALLBACK));
        assert_eq!(param(&to, "error").unwrap(), error);
        assert!(param(&to, "iss").is_some());
    }

    let fields = world.ask();
    let page = browser.sign_in(&world, &path(&fields), "a").await;
    assert!(page.body.contains("on <strong>this computer</strong>") || page.body.contains("this computer"));
    let policy = page.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.contains("frame-ancestors 'none'"));
    let key = form_key(&page);
    let form = |key: &str, answer: &str, redirect: &str| {
        let mut form: Vec<(String, String)> = fields.iter().map(|(k, v)| ((*k).into(), v.clone())).collect();
        form[1].1 = redirect.into();
        form.extend([("form_key".into(), key.into()), ("answer".into(), answer.into())]);
        form
    };
    for (form, status) in [
        (form("guess", "allow", CALLBACK), StatusCode::FORBIDDEN),
        (
            form(&key, "allow", "https://evil.test/callback"),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let form: Vec<_> = form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            browser.post(&world, "/oauth/authorize", &form).await.status,
            status
        );
    }
    let cancel = form(&key, "cancel", CALLBACK);
    let cancel: Vec<_> = cancel.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let to = browser.post(&world, "/oauth/authorize", &cancel).await.location();
    assert_eq!(param(&to, "error").unwrap(), "access_denied");
}

#[sqlx::test]
async fn a_sign_in_belongs_to_one_browser_and_works_once(pool: PgPool) {
    let world = world(&pool).await;
    let mut mine = Browser::default();
    let google = mine.get(&world, "/seller").await.location();
    let code = format!("me.{}", param(&google, "nonce").unwrap());
    let query = encode(&[("code", &code), ("state", &param(&google, "state").unwrap())]);
    let back = format!("/seller/sign-in/google?{query}");

    // Following somebody else's half-finished sign-in does not sign me in as them.
    let victim = Browser::default().get(&world, &back).await;
    assert_eq!(victim.status, StatusCode::BAD_REQUEST);
    let copy = Browser(mine.0.clone());
    assert_eq!(mine.get(&world, &back).await.status, StatusCode::SEE_OTHER);
    let mut copy = copy;
    assert_eq!(copy.get(&world, &back).await.status, StatusCode::BAD_REQUEST);

    // A token Google made for another sign-in is refused.
    let mut again = Browser::default();
    let google = again.get(&world, "/seller").await.location();
    let query = encode(&[
        ("code", "me.old-nonce"),
        ("state", &param(&google, "state").unwrap()),
    ]);
    let wrong = again
        .get(&world, &format!("/seller/sign-in/google?{query}"))
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_GATEWAY);
    assert!(!again.0.contains_key("gt_session"));
}

#[sqlx::test]
async fn staff_can_undo_a_mistaken_sale(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = selling::sign_in(&pool, "test", "a").await.unwrap();
    selling::update_store(&pool, seller, "Attic finds", "a@b.test", "14 days.")
        .await
        .unwrap();
    let facts = selling::Facts {
        title: Some("Boots".into()),
        category: Some("clothes-accessories".into()),
        price: Some(5.0),
        ..Default::default()
    };
    let boots = selling::draft(&pool, seller, "boots", facts).await.unwrap();
    assert!(selling::undo_sale(&pool, &boots.public_id).await.is_err());
    sqlx::query("UPDATE items SET status = 'sold'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        selling::undo_sale(&pool, &boots.public_id).await.unwrap().status,
        "draft"
    );
    let action: String = sqlx::query_scalar("SELECT action FROM listing_changes ORDER BY id DESC LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(action, "staff_undo_sale");
}
