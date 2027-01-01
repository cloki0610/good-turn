//! The JSON API. Text a seller wrote sits under `seller_text`, apart from the
//! facts we control, so an agent can tell which words are not ours.

use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

use super::Shared;
use crate::catalog::{self, Item, Problem, SearchError, SearchParams};

pub async fn search(State(app): State<Shared>, RawQuery(query): RawQuery) -> Response {
    let (params, problems) = SearchParams::parse(query.as_deref().unwrap_or_default());
    if !problems.is_empty() {
        return invalid(&problems);
    }
    let checked_at = Utc::now();
    match catalog::search(&app.pool, &params).await {
        Ok(results) => {
            let items: Vec<_> = results
                .items
                .iter()
                .map(|item| item_json(item, &app.config.public_url, checked_at, false))
                .collect();
            Json(json!({
                "match": results.matched,
                "total": results.total,
                "page": params.page,
                "pages": results.pages,
                "per_page": params.per_page,
                "items": items,
                "filters": results.facets,
            }))
            .into_response()
        }
        Err(SearchError::Invalid(problems)) => invalid(&problems),
        Err(SearchError::Database(error)) => failed(&error),
    }
}

pub async fn item(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    let checked_at = Utc::now();
    match catalog::get(&app.pool, &id).await {
        Ok(Some(item)) => Json(item_json(&item, &app.config.public_url, checked_at, true)).into_response(),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no item with that id.",
        ),
        Err(error) => failed(&error),
    }
}

fn item_json(item: &Item, public_url: &str, checked_at: DateTime<Utc>, full: bool) -> Value {
    let mut value = json!({
        "id": item.public_id,
        "photo_url": item.photo.as_ref().map(|photo| format!("{public_url}/photos/{photo}")),
        "price": {
            "amount_minor": item.price_minor,
            "currency": item.currency,
            "text": price_text(item.price_minor, &item.currency),
        },
        "availability": {
            "status": item.status,
            "checked_at": checked_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        },
        "category": { "value": item.category_slug, "label": item.category_name },
        // null means that nobody has graded it.
        "condition": item.condition().map(|c| json!({ "value": c.code(), "label": c.label() })),
        "store": { "value": item.store_slug, "label": item.store_name },
        "seller_text": {
            "title": item.title,
            "size": item.size,
            "measurements": item.measurements,
            "faults": item.faults,
            "unknowns": item.unknowns,
        },
    });
    if full {
        value["seller_text"]["description"] = json!(item.description);
    }
    value
}

fn invalid(problems: &[Problem]) -> Response {
    let body = json!({ "error": {
        "code": "invalid_search",
        "message": "Some search values need fixing.",
        "problems": problems,
    }});
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

fn failed(cause: &sqlx::Error) -> Response {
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
        "This address only answers GET.",
    )
}

pub fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

/// An amount as shown to people: $12.50.
fn price_text(minor: i64, currency: &str) -> String {
    let amount = catalog::decimal(minor);
    match currency {
        "USD" => format!("${amount}"),
        "GBP" => format!("£{amount}"),
        other => format!("{amount} {other}"),
    }
}
