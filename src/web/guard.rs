//! Decides which seller a call to the seller tools comes from.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};
use sqlx::PgPool;

use super::api;
use crate::{
    accounts,
    config::Config,
    selling::{self, Seller},
};

#[derive(Clone)]
pub struct Guard {
    pool: PgPool,
    /// Set only on a seller's own computer. See [`Config::test_seller_token`].
    test_token: Option<Arc<str>>,
    /// Tells an AI app where to start signing in.
    challenge: HeaderValue,
}

impl Guard {
    pub fn new(pool: PgPool, config: &Config) -> Self {
        let challenge = match &config.google {
            Some(_) => format!(
                r#"Bearer resource_metadata="{}/.well-known/oauth-protected-resource/seller/mcp", scope="store""#,
                config.public_url
            ),
            None => "Bearer".into(),
        };
        Self {
            pool,
            test_token: config.test_seller_token.as_deref().map(Arc::from),
            challenge: challenge.parse().expect("the public address fits in a header"),
        }
    }

    async fn seller(&self, token: &str) -> Result<Option<Seller>, sqlx::Error> {
        if self.test_token.as_deref() == Some(token) {
            return selling::sign_in(&self.pool, "test", "test-seller")
                .await
                .map(Some);
        }
        accounts::app_seller(&self.pool, token).await
    }
}

pub async fn require(State(guard): State<Guard>, mut request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.to_owned());
    let seller = match &token {
        Some(token) => guard.seller(token).await,
        None => Ok(None),
    };
    match seller {
        Ok(Some(seller)) => {
            request.extensions_mut().insert(seller);
            next.run(request).await
        }
        Ok(None) => {
            let mut response = api::error(
                StatusCode::UNAUTHORIZED,
                "sign_in_needed",
                "Sign in to manage a store.",
            );
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, guard.challenge);
            response
        }
        Err(cause) => api::failed(&cause),
    }
}
