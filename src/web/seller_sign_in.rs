//! Decides which seller a request comes from. For now that is one test seller
//! with a shared token. Google sign-in replaces it, and the tools stay as they are.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};
use sqlx::PgPool;

use super::api;
use crate::selling;

#[derive(Clone)]
pub struct Guard {
    pool: PgPool,
    expected: Arc<str>,
}

impl Guard {
    pub fn new(pool: PgPool, token: &str) -> Self {
        Self {
            pool,
            expected: format!("Bearer {token}").into(),
        }
    }
}

pub async fn require(State(guard): State<Guard>, mut request: Request, next: Next) -> Response {
    let given = request.headers().get(header::AUTHORIZATION);
    if given.map(HeaderValue::as_bytes) != Some(guard.expected.as_bytes()) {
        let mut response = api::error(
            StatusCode::UNAUTHORIZED,
            "sign_in_needed",
            "Sign in to manage a store.",
        );
        let scheme = HeaderValue::from_static("Bearer");
        response.headers_mut().insert(header::WWW_AUTHENTICATE, scheme);
        return response;
    }
    match selling::sign_in(&guard.pool, "test", "test-seller").await {
        Ok(seller) => {
            request.extensions_mut().insert(seller);
            next.run(request).await
        }
        Err(cause) => api::failed(&cause),
    }
}
