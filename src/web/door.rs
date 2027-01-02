//! What every page for sellers needs: who is looking, how a page is drawn, and
//! where someone goes to sign in.

use std::{sync::Arc, time::Duration};

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use minijinja::{Environment, context};
use sqlx::PgPool;
use tokio::sync::Semaphore;

use crate::{
    accounts::{self, SignIn, apps::Apps, google::Google},
    config::Config,
    selling::Seller,
};

pub struct Door {
    pub pool: PgPool,
    /// Without it, sellers can sign in only with the test token, on their own computer.
    pub google: Option<Google>,
    pub test_token: Option<String>,
    pub public_url: String,
    pub http: reqwest::Client,
    pub apps: Apps,
    /// A large photo takes much memory while it is re-saved, so only a few are at a time.
    pub photo_desk: Semaphore,
    pages: Environment<'static>,
}

pub type Shared = Arc<Door>;
pub type Reply = Result<Response, Failure>;

pub const STATE_COOKIE: &str = "gt_sign_in";
pub const SESSION_COOKIE: &str = "gt_session";

pub fn door(pool: PgPool, config: &Config) -> Shared {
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
        ("item.html", include_str!("pages/item.html")),
        ("message.html", include_str!("pages/message.html")),
        ("test_sign_in.html", include_str!("pages/test_sign_in.html")),
    ] {
        pages
            .add_template(name, source)
            .expect("the pages are part of the program");
    }
    let local = !config.public_url.starts_with("https://");
    Arc::new(Door {
        pool,
        google: config.google.clone(),
        test_token: config.test_seller_token.clone(),
        public_url: config.public_url.clone(),
        http,
        apps: Apps::new(config.ai_apps.clone(), local),
        photo_desk: Semaphore::new(2),
        pages,
    })
}

pub enum Failure {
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
    pub fn page(&self, status: StatusCode, name: &str, values: minijinja::Value) -> Response {
        let html = self
            .pages
            .get_template(name)
            .and_then(|page| page.render(values))
            .expect("the pages are part of the program");
        let policy =
            "default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'";
        let headers = [
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ];
        (status, headers, Html(html)).into_response()
    }

    pub fn message(&self, status: StatusCode, heading: &str, text: &str) -> Response {
        self.page(status, "message.html", context! { heading, text })
    }

    /// The same, with a way back to one of our own pages.
    pub fn message_with_way_back(
        &self,
        status: StatusCode,
        heading: &str,
        text: &str,
        back: &str,
    ) -> Response {
        self.page(status, "message.html", context! { heading, text, back })
    }

    /// Cookies are locked to HTTPS and to this host, except on the seller's own computer.
    pub fn cookie(&self, name: &str, value: &str, seconds: i32) -> HeaderValue {
        let secure = self.public_url.starts_with("https://");
        let (prefix, flag) = if secure { ("__Host-", "; Secure") } else { ("", "") };
        // Lax, because Google sends the seller back to us from another site.
        format!("{prefix}{name}={value}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax{flag}")
            .parse()
            .expect("our own secrets are plain text")
    }

    pub fn read_cookie<'h>(&self, headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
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

    pub async fn visitor(&self, headers: &HeaderMap) -> Result<Option<Visitor>, sqlx::Error> {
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
    pub async fn sender(&self, headers: &HeaderMap, form_key: &str) -> Result<Seller, Failure> {
        match self.visitor(headers).await? {
            Some(visitor) if visitor.form_key == form_key => Ok(visitor.seller),
            _ => Err(Failure::Page(self.message(
                StatusCode::FORBIDDEN,
                "Start again",
                "You were signed out, or this page is too old. Go back to where you started and try again.",
            ))),
        }
    }

    pub fn callback(&self) -> String {
        format!("{}/seller/sign-in/google", self.public_url)
    }

    /// Sends someone to sign in, and remembers which page of ours they wanted.
    pub async fn sign_in(&self, return_to: &str) -> Reply {
        let Some(google) = &self.google else {
            return Ok(self.page(StatusCode::OK, "test_sign_in.html", context! { return_to }));
        };
        let state = accounts::secret();
        let sign_in = SignIn {
            nonce: accounts::secret(),
            verifier: accounts::secret(),
            return_to: return_to.to_owned(),
        };
        accounts::remember_sign_in(&self.pool, &state, &sign_in).await?;
        let url = google.sign_in_url(&self.callback(), &state, &sign_in);
        // Ties the sign-in to this browser, so nobody can finish theirs in someone else's.
        let cookie = self.cookie(STATE_COOKIE, &state, accounts::SIGN_IN_MINUTES * 60);
        Ok(([(header::SET_COOKIE, cookie)], Redirect::to(&url)).into_response())
    }

    /// Opens a session in this browser for someone who has proved who they are.
    pub async fn welcome(&self, seller: Seller, return_to: &str) -> Reply {
        let session = accounts::open_session(&self.pool, seller).await?;
        let mut response = Redirect::to(return_to).into_response();
        for cookie in [
            self.cookie(SESSION_COOKIE, &session, accounts::SESSION_HOURS * 3600),
            self.cookie(STATE_COOKIE, "", 0),
        ] {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
        Ok(response)
    }
}

/// Someone who is signed in to the website.
pub struct Visitor {
    pub seller: Seller,
    pub form_key: String,
}
