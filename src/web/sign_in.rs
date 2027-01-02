//! The pages and addresses a seller and their AI app go through to sign in.
//!
//! The seller proves who they are at Google. We then ask them whether the app
//! may manage their store, and give the app its own tokens (OAuth 2.1, as the
//! Model Context Protocol asks). Google's tokens are never kept or passed on.

use axum::{
    Form, Json, Router,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use minijinja::context;
use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::door::{Door, Failure, Reply, SESSION_COOKIE, STATE_COOKIE, Shared};
use crate::{
    accounts::{
        self, Approval, Tokens,
        apps::{App, is_loopback},
    },
    selling,
};

pub fn routes(door: Shared) -> Router {
    let pages = Router::new()
        .route("/seller/sign-out", post(sign_out))
        .route("/seller/apps/{id}/remove", post(remove_app));
    let ways_in = if door.google.is_some() {
        Router::new()
            .route("/.well-known/oauth-protected-resource", get(resource))
            .route("/.well-known/oauth-protected-resource/seller/mcp", get(resource))
            .route("/.well-known/oauth-authorization-server", get(server))
            .route("/oauth/authorize", get(ask).post(answer))
            .route("/oauth/token", post(token))
            .route("/seller/sign-in/google", get(back_from_google))
    } else {
        Router::new().route("/seller/sign-in/test", post(test_sign_in))
    };
    pages.merge(ways_in).with_state(door)
}

impl Door {
    pub fn resource(&self) -> String {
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
        return door.sign_in(here).await;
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
    let Some(google) = &door.google else {
        return door.sign_in("/seller").await;
    };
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
    door.welcome(seller, &sign_in.return_to).await
}

#[derive(Deserialize)]
struct TestSignIn {
    token: String,
    return_to: String,
}

/// For trying the pages on your own computer, without Google. The settings
/// allow a test token nowhere else.
async fn test_sign_in(State(door): State<Shared>, Form(form): Form<TestSignIn>) -> Reply {
    if door.test_token.as_deref() != Some(&form.token) || !form.return_to.starts_with("/seller") {
        return Ok(door.message_with_way_back(
            StatusCode::FORBIDDEN,
            "That is not the test token",
            "Use the value of TEST_SELLER_TOKEN that you started Good Turn with.",
            "/seller",
        ));
    }
    let seller = selling::test_seller(&door.pool).await?;
    door.welcome(seller, &form.return_to).await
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
