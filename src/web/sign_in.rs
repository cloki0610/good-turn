//! The pages and addresses a seller and their AI app go through to sign in.
//!
//! The seller proves who they are at Google. We then ask them whether the app
//! may manage their store, and give the app its own tokens (OAuth 2.1, as the
//! Model Context Protocol asks). Google's tokens are never kept or passed on.

use std::{sync::Arc, time::Duration};

use axum::{
    Form, Json, Router,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use minijinja::{Environment, context};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use url::Url;

use crate::{
    accounts::{
        self, Approval, SignIn, Tokens,
        apps::{App, Apps, is_loopback},
        google::Google,
    },
    config::Config,
    selling::{self, Seller},
};

struct Door {
    pool: PgPool,
    google: Google,
    public_url: String,
    http: reqwest::Client,
    apps: Apps,
    pages: Environment<'static>,
}

type Shared = Arc<Door>;
type Reply = Result<Response, Failure>;

const STATE_COOKIE: &str = "gt_sign_in";
const SESSION_COOKIE: &str = "gt_session";

pub fn routes(pool: PgPool, config: &Config, google: Google) -> Router {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .user_agent("good-turn")
        .build()
        .expect("the settings are fixed");
    let mut pages = Environment::new();
    for (name, source) in [
        ("layout.html", include_str!("pages/layout.html")),
        ("approve.html", include_str!("pages/approve.html")),
        ("seller.html", include_str!("pages/seller.html")),
        ("message.html", include_str!("pages/message.html")),
    ] {
        pages
            .add_template(name, source)
            .expect("the pages are part of the program");
    }
    let local = !config.public_url.starts_with("https://");
    let door = Arc::new(Door {
        pool,
        google,
        public_url: config.public_url.clone(),
        http,
        apps: Apps::new(config.ai_apps.clone(), local),
        pages,
    });
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(resource))
        .route("/.well-known/oauth-protected-resource/seller/mcp", get(resource))
        .route("/.well-known/oauth-authorization-server", get(server))
        .route("/oauth/authorize", get(ask).post(answer))
        .route("/oauth/token", post(token))
        .route("/seller", get(seller_page))
        .route("/seller/pages.css", get(style))
        .route("/seller/sign-in/google", get(back_from_google))
        .route("/seller/sign-out", post(sign_out))
        .route("/seller/apps/{id}/remove", post(remove_app))
        .with_state(door)
}

enum Failure {
    Database(sqlx::Error),
    /// Shown to the person, because there is nowhere safe to send them.
    Page(Response),
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Database(cause) => super::api::failed(&cause),
            Self::Page(page) => page,
        }
    }
}

impl Door {
    fn page(&self, status: StatusCode, name: &str, values: minijinja::Value) -> Response {
        let html = self
            .pages
            .get_template(name)
            .and_then(|page| page.render(values))
            .expect("the pages are part of the program");
        let policy = "default-src 'none'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'";
        let headers = [
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ];
        (status, headers, Html(html)).into_response()
    }

    fn message(&self, status: StatusCode, heading: &str, text: &str) -> Response {
        self.page(status, "message.html", context! { heading, text })
    }

    /// Cookies are locked to HTTPS and to this host, except on the seller's own computer.
    fn cookie(&self, name: &str, value: &str, seconds: i32) -> HeaderValue {
        let secure = self.public_url.starts_with("https://");
        let (prefix, flag) = if secure { ("__Host-", "; Secure") } else { ("", "") };
        // Lax, because Google sends the seller back to us from another site.
        format!("{prefix}{name}={value}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax{flag}")
            .parse()
            .expect("our own secrets are plain text")
    }

    fn read_cookie<'h>(&self, headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
        let secure = self.public_url.starts_with("https://");
        let prefix = if secure { "__Host-" } else { "" };
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split("; "))
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| key.strip_prefix(prefix) == Some(name))
            .map(|(_, value)| value)
    }

    async fn visitor(&self, headers: &HeaderMap) -> Result<Option<Visitor>, sqlx::Error> {
        let Some(token) = self.read_cookie(headers, SESSION_COOKIE) else {
            return Ok(None);
        };
        let seller = accounts::session(&self.pool, token).await?;
        Ok(seller.map(|seller| Visitor {
            seller,
            // Only a page we made for this browser can know it, so other sites can't send our forms.
            form_key: accounts::challenge(&format!("form:{token}")),
        }))
    }

    /// The seller who sent a form from one of our pages.
    async fn sender(&self, headers: &HeaderMap, form_key: &str) -> Result<Seller, Failure> {
        match self.visitor(headers).await? {
            Some(visitor) if visitor.form_key == form_key => Ok(visitor.seller),
            _ => Err(Failure::Page(self.message(
                StatusCode::FORBIDDEN,
                "Start again",
                "You were signed out, or this page is too old. Go back to where you started and try again.",
            ))),
        }
    }

    fn callback(&self) -> String {
        format!("{}/seller/sign-in/google", self.public_url)
    }

    /// Sends someone to Google, and remembers which page of ours they wanted.
    async fn to_google(&self, return_to: &str) -> Reply {
        let state = accounts::secret();
        let sign_in = SignIn {
            nonce: accounts::secret(),
            verifier: accounts::secret(),
            return_to: return_to.to_owned(),
        };
        accounts::remember_sign_in(&self.pool, &state, &sign_in).await?;
        let url = self.google.sign_in_url(&self.callback(), &state, &sign_in);
        // Ties the sign-in to this browser, so nobody can finish theirs in someone else's.
        let cookie = self.cookie(STATE_COOKIE, &state, accounts::SIGN_IN_MINUTES * 60);
        Ok(([(header::SET_COOKIE, cookie)], Redirect::to(&url)).into_response())
    }

    fn resource(&self) -> String {
        format!("{}/seller/mcp", self.public_url)
    }

    /// Answers an app at its own address, which was checked before.
    fn back_to_app(&self, request: &Request, answer: (&str, &str)) -> Response {
        let mut url = Url::parse(&request.redirect_uri).expect("the address was checked");
        url.query_pairs_mut().append_pair(answer.0, answer.1);
        if let Some(state) = &request.state {
            url.query_pairs_mut().append_pair("state", state);
        }
        // Lets the app see that the answer is from us (RFC 9207).
        url.query_pairs_mut().append_pair("iss", &self.public_url);
        Redirect::to(url.as_str()).into_response()
    }

    /// Checks who is asking and where the answer would go. Until both are known
    /// to be right, the person stays on our page.
    async fn check(&self, request: &Request) -> Result<App, Failure> {
        let app = self.apps.find(&self.http, &request.client_id).await;
        let Some(app) = app else {
            return Err(Failure::Page(self.message(
                StatusCode::BAD_REQUEST,
                "We don't know this app",
                "Good Turn works with a short list of AI apps, and this one is not on it or can't be checked now.",
            )));
        };
        if !app.allows(&request.redirect_uri) {
            return Err(Failure::Page(self.message(
                StatusCode::BAD_REQUEST,
                "This link is not safe",
                "It would send you to an address that does not belong to the app. Close this page, and connect \
                 Good Turn from inside your AI app.",
            )));
        }
        let wrong = if request.response_type != "code" {
            Some("unsupported_response_type")
        } else if request.code_challenge_method != "S256" || request.code_challenge.len() != 43 {
            Some("invalid_request")
        } else if !self.is_ours(request.resource.as_deref()) {
            Some("invalid_target")
        } else {
            None
        };
        match wrong {
            Some(error) => Err(Failure::Page(self.back_to_app(request, ("error", error)))),
            None => Ok(app),
        }
    }

    /// Our tokens open only the seller tools. An app that names something else is told so.
    fn is_ours(&self, resource: Option<&str>) -> bool {
        resource.is_none_or(|r| r.trim_end_matches('/') == self.resource())
    }
}

struct Visitor {
    seller: Seller,
    form_key: String,
}

async fn resource(State(door): State<Shared>) -> Json<serde_json::Value> {
    Json(json!({
        "resource": door.resource(),
        "resource_name": "Good Turn for sellers",
        "authorization_servers": [door.public_url],
        "scopes_supported": ["store"],
        "bearer_methods_supported": ["header"],
    }))
}

async fn server(State(door): State<Shared>) -> Json<serde_json::Value> {
    let url = &door.public_url;
    Json(json!({
        "issuer": url,
        "authorization_endpoint": format!("{url}/oauth/authorize"),
        "token_endpoint": format!("{url}/oauth/token"),
        "scopes_supported": ["store"],
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// What an app sends with the seller. Missing parts are empty and fail the checks.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Request {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    code_challenge: String,
    code_challenge_method: String,
    state: Option<String>,
    resource: Option<String>,
}

async fn ask(
    State(door): State<Shared>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Query(request): Query<Request>,
) -> Reply {
    let app = door.check(&request).await?;
    let Some(visitor) = door.visitor(&headers).await? else {
        let here = uri.path_and_query().map_or("/seller", |p| p.as_str());
        return door.to_google(here).await;
    };
    let target = Url::parse(&request.redirect_uri).expect("the address was checked");
    let host = Url::parse(&app.client_id).expect("the address was checked");
    let mut fields = vec![
        ("client_id", request.client_id),
        ("redirect_uri", request.redirect_uri),
        ("response_type", request.response_type),
        ("code_challenge", request.code_challenge),
        ("code_challenge_method", request.code_challenge_method),
    ];
    fields.extend(request.state.map(|state| ("state", state)));
    fields.extend(request.resource.map(|resource| ("resource", resource)));
    let values = context! {
        app => app.name,
        host => host.host_str(),
        target => target.host_str(),
        local => is_loopback(&target),
        form_key => visitor.form_key,
        fields,
    };
    Ok(door.page(StatusCode::OK, "approve.html", values))
}

#[derive(Deserialize)]
struct Answer {
    form_key: String,
    answer: String,
    #[serde(flatten)]
    request: Request,
}

async fn answer(State(door): State<Shared>, headers: HeaderMap, Form(form): Form<Answer>) -> Reply {
    let seller = door.sender(&headers, &form.form_key).await?;
    // The form went through the browser, so nothing in it is taken on trust.
    let request = form.request;
    let app = door.check(&request).await?;
    if form.answer != "allow" {
        return Ok(door.back_to_app(&request, ("error", "access_denied")));
    }
    let approval = Approval {
        client_id: &app.client_id,
        app_name: &app.name,
        redirect_uri: &request.redirect_uri,
        code_challenge: &request.code_challenge,
    };
    let code = accounts::approve(&door.pool, seller, approval).await?;
    Ok(door.back_to_app(&request, ("code", &code)))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TokenRequest {
    grant_type: String,
    client_id: String,
    code: String,
    code_verifier: String,
    redirect_uri: Option<String>,
    refresh_token: String,
    resource: Option<String>,
}

async fn token(State(door): State<Shared>, Form(form): Form<TokenRequest>) -> Response {
    let refuse = |error: &str| {
        let no_store = [(header::CACHE_CONTROL, "no-store")];
        (StatusCode::BAD_REQUEST, no_store, Json(json!({ "error": error }))).into_response()
    };
    if !door.is_ours(form.resource.as_deref()) {
        return refuse("invalid_target");
    }
    let (pool, id) = (&door.pool, &form.client_id);
    let tokens = match form.grant_type.as_str() {
        "authorization_code" => {
            let uri = form.redirect_uri.as_deref();
            accounts::redeem_code(pool, id, &form.code, uri, &form.code_verifier).await
        }
        "refresh_token" => accounts::refresh(pool, id, &form.refresh_token).await,
        _ => return refuse("unsupported_grant_type"),
    };
    match tokens {
        Ok(Some(Tokens { access, refresh })) => {
            let body = json!({
                "access_token": access,
                "token_type": "Bearer",
                "expires_in": accounts::ACCESS_SECONDS,
                "refresh_token": refresh,
                "scope": "store",
            });
            ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
        }
        Ok(None) => refuse("invalid_grant"),
        Err(cause) => super::api::failed(&cause),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct GoogleAnswer {
    code: String,
    state: String,
}

async fn back_from_google(
    State(door): State<Shared>,
    headers: HeaderMap,
    Query(reply): Query<GoogleAnswer>,
) -> Reply {
    let same_browser = door.read_cookie(&headers, STATE_COOKIE) == Some(&reply.state);
    let sign_in = if same_browser && !reply.state.is_empty() {
        accounts::take_sign_in(&door.pool, &reply.state).await?
    } else {
        None
    };
    let (Some(sign_in), false) = (sign_in, reply.code.is_empty()) else {
        return Ok(door.message(
            StatusCode::BAD_REQUEST,
            "You are not signed in",
            "The sign-in was cancelled or took too long. Go back to where you started and try again.",
        ));
    };
    let google = &door.google;
    let subject = match google
        .who(&door.http, &door.callback(), &reply.code, &sign_in)
        .await
    {
        Ok(subject) => subject,
        Err(cause) => {
            tracing::error!(%cause, "sign-in with Google failed");
            return Ok(door.message(
                StatusCode::BAD_GATEWAY,
                "Google sign-in did not work",
                "This is a problem on our side or Google's. Try again in a few minutes.",
            ));
        }
    };
    let seller = selling::sign_in(&door.pool, "google", &subject).await?;
    let session = accounts::open_session(&door.pool, seller).await?;
    let mut response = Redirect::to(&sign_in.return_to).into_response();
    for cookie in [
        door.cookie(SESSION_COOKIE, &session, accounts::SESSION_HOURS * 3600),
        door.cookie(STATE_COOKIE, "", 0),
    ] {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

async fn seller_page(State(door): State<Shared>, headers: HeaderMap) -> Reply {
    let Some(visitor) = door.visitor(&headers).await? else {
        return door.to_google("/seller").await;
    };
    let apps: Vec<_> = accounts::connected_apps(&door.pool, visitor.seller)
        .await?
        .into_iter()
        .map(|app| {
            let date = app.approved_at.format("%-d %B %Y").to_string();
            context! { id => app.id, name => app.app_name, date }
        })
        .collect();
    let values = context! { apps, form_key => visitor.form_key, address => door.resource() };
    Ok(door.page(StatusCode::OK, "seller.html", values))
}

#[derive(Deserialize)]
struct Keyed {
    form_key: String,
}

async fn remove_app(
    State(door): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(form): Form<Keyed>,
) -> Reply {
    let seller = door.sender(&headers, &form.form_key).await?;
    accounts::disconnect(&door.pool, seller, id).await?;
    Ok(Redirect::to("/seller").into_response())
}

async fn sign_out(State(door): State<Shared>, headers: HeaderMap, Form(form): Form<Keyed>) -> Reply {
    door.sender(&headers, &form.form_key).await?;
    if let Some(token) = door.read_cookie(&headers, SESSION_COOKIE) {
        accounts::close_session(&door.pool, token).await?;
    }
    let text = "Your AI apps still have access. To change that, sign in again and remove them.";
    let mut response = door.message(StatusCode::OK, "You are signed out", text);
    let cookie = door.cookie(SESSION_COOKIE, "", 0);
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(response)
}

async fn style() -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, "text/css; charset=utf-8"),
        (header::CACHE_CONTROL, "public, max-age=3600"),
    ];
    (headers, include_str!("pages/pages.css"))
}
