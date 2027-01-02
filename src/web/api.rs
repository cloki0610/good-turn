//! The JSON API.

use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use serde_json::json;
use sqlx::PgPool;

use super::Shared;
use crate::{
    catalog::{self, Problem, SearchError, SearchParams},
    selling,
    view::{ItemView, SearchView},
};

pub async fn search(State(app): State<Shared>, RawQuery(query): RawQuery) -> Response {
    let (params, problems) = SearchParams::parse(query.as_deref().unwrap_or_default());
    if !problems.is_empty() {
        return invalid(&problems);
    }
    let checked_at = Utc::now();
    match catalog::search(&app.pool, &params).await {
        Ok(results) => Json(SearchView::new(
            results,
            &params,
            &app.config.public_url,
            checked_at,
        ))
        .into_response(),
        Err(SearchError::Invalid(problems)) => invalid(&problems),
        Err(SearchError::Database(error)) => failed(&error),
    }
}

pub async fn item(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    let checked_at = Utc::now();
    match catalog::get(&app.pool, &id).await {
        Ok(Some(item)) => Json(ItemView::full(&item, &app.config.public_url, checked_at)).into_response(),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no item with that id.",
        ),
        Err(error) => failed(&error),
    }
}

/// A photo that a seller uploaded.
pub async fn photo(State(pool): State<PgPool>, uri: Uri) -> Response {
    match selling::photo(&pool, uri.path().trim_start_matches('/')).await {
        Ok(Some(photo)) => ([(header::CONTENT_TYPE, "image/jpeg")], photo).into_response(),
        Ok(None) => not_found().await,
        Err(cause) => failed(&cause),
    }
}

fn invalid(problems: &[Problem]) -> Response {
    let body = json!({ "error": {
        "code": "invalid_search",
        "message": "Some search values need fixing.",
        "problems": problems,
    }});
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

pub fn failed(cause: &sqlx::Error) -> Response {
    tracing::error!(%cause, "database error");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Something went wrong on our side. Try again shortly.",
    )
}

pub async fn not_found() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "not_found",
        "There is nothing at this address.",
    )
}

pub async fn wrong_method() -> Response {
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "wrong_method",
        "This address does not answer that kind of request.",
    )
}

pub fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}
