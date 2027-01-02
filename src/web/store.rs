//! The pages where a seller does what their AI app can't do for them: add a
//! photo, and confirm a payment link. They can check a payment here too.

use std::io::{Cursor, Write};

use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State, multipart::MultipartError},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use minijinja::context;
use serde::Deserialize;

use super::door::{Door, Failure, Reply, Shared};
use crate::{
    accounts, photo,
    selling::{self, Listing, Refusal},
    view::Money,
};

const SKILL: &str = include_str!("../../skills/selling-on-good-turn/SKILL.md");

pub fn routes(door: Shared) -> Router {
    Router::new()
        .route("/seller", get(home))
        .route("/seller/pages.css", get(style))
        .route("/seller/selling-on-good-turn.zip", get(skill))
        .route("/seller/items/{id}", get(item))
        .route("/seller/items/{id}/payment-link", post(confirm_link))
        .route("/seller/items/{id}/payment", post(check_payment))
        .with_state(door)
}

/// Apart from the rest, because an upload may take longer.
pub fn uploads(door: Shared) -> Router {
    Router::new()
        .route("/seller/items/{id}/photo", post(add_photo))
        .layer(DefaultBodyLimit::max(photo::UPLOAD_MAX + 64 * 1024))
        .with_state(door)
}

fn page_of(id: &str) -> String {
    format!("/seller/items/{id}")
}

impl Door {
    /// Shows why something was not done, with a way back to where the seller was.
    fn refusal(&self, refusal: Refusal, back: &str) -> Failure {
        let text = match refusal {
            Refusal::Database(cause) => return Failure::Database(cause),
            Refusal::Because(text) => text,
            Refusal::Invalid(problems) => {
                let messages: Vec<_> = problems.into_iter().map(|p| p.message).collect();
                messages.join(" ")
            }
        };
        Failure::Page(self.message_with_way_back(StatusCode::CONFLICT, "Nothing was changed", &text, back))
    }

    fn bad_photo(&self, text: &str, id: &str) -> Failure {
        let status = StatusCode::BAD_REQUEST;
        Failure::Page(self.message_with_way_back(status, "The photo was not added", text, &page_of(id)))
    }
}

async fn home(State(door): State<Shared>, headers: HeaderMap) -> Reply {
    let Some(visitor) = door.visitor(&headers).await? else {
        return door.sign_in("/seller").await;
    };
    let seller = visitor.seller;
    let store = match selling::overview(&door.pool, seller).await {
        Ok((store, _)) => Some(store),
        Err(Refusal::Because(_)) => None,
        Err(refusal) => return Err(door.refusal(refusal, "/seller")),
    };
    let mut lists = Vec::new();
    if store.is_some() {
        for (status, heading) in [
            ("held", "Payments to check"),
            ("draft", "Not on sale yet"),
            ("available", "On sale"),
        ] {
            let listings = selling::list(&door.pool, seller, status)
                .await
                .map_err(|refusal| door.refusal(refusal, "/seller"))?;
            let items: Vec<_> = listings
                .into_iter()
                .map(|listing| {
                    let note = next_step(&listing);
                    context! { id => listing.public_id, title => listing.title, note }
                })
                .collect();
            if !items.is_empty() {
                lists.push(context! { heading, items });
            }
        }
    }
    let apps: Vec<_> = accounts::connected_apps(&door.pool, seller)
        .await?
        .into_iter()
        .map(|app| {
            let date = app.approved_at.format("%-d %B %Y").to_string();
            context! { id => app.id, name => app.app_name, date }
        })
        .collect();
    let values = context! {
        store => store.map(|store| context! { name => store.name, status => store.status }),
        lists,
        apps,
        form_key => visitor.form_key,
        address => door.resource(),
    };
    Ok(door.page(StatusCode::OK, "seller.html", values))
}

/// What the seller can do next with an item, in a few words.
fn next_step(listing: &Listing) -> &'static str {
    let needs = listing.missing();
    match listing.status.as_str() {
        "held" => "Someone may have paid",
        "available" => "",
        _ if listing.photo.is_none() => "Add a photo",
        _ if listing.payment_link.is_some() && !listing.payment_link_confirmed => "Confirm the payment link",
        _ if needs.is_empty() => "Ready. Ask your AI app to put it on sale",
        _ => "Your AI app needs more details",
    }
}

async fn item(State(door): State<Shared>, headers: HeaderMap, Path(id): Path<String>) -> Reply {
    let Some(visitor) = door.visitor(&headers).await? else {
        return door.sign_in(&page_of(&id)).await;
    };
    let listing = selling::get(&door.pool, visitor.seller, &id)
        .await
        .map_err(|refusal| door.refusal(refusal, "/seller"))?;
    let money = |minor: Option<i64>| minor.map(|minor| Money::new(minor).text);
    // The page has its own sections for the photo and the payment link.
    let needs: Vec<_> = listing
        .missing()
        .into_iter()
        .filter(|need| {
            need.field != "photo" && (need.field != "payment_link" || listing.payment_link.is_none())
        })
        .map(|need| need.field)
        .collect();
    let values = context! {
        form_key => visitor.form_key,
        id,
        needs,
        ready => listing.missing().is_empty(),
        price => money(listing.price_minor),
        postage => money(listing.postage_minor),
        total => money(listing.total_minor()),
        provider => listing.provider(),
        item => minijinja::value::Serde(listing),
    };
    Ok(door.page(StatusCode::OK, "item.html", values))
}

async fn add_photo(
    State(door): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    mut form: Multipart,
) -> Reply {
    let broken = |cause: MultipartError| {
        let text = match cause.status() {
            StatusCode::PAYLOAD_TOO_LARGE => "This file is larger than 15 MB. Use a smaller one.",
            _ => "The photo did not arrive in full. Try again.",
        };
        door.bad_photo(text, &id)
    };
    // The key comes first, so nothing large is read for a stranger.
    let key = match form.next_field().await.map_err(broken)? {
        Some(field) if field.name() == Some("form_key") => field.text().await.map_err(broken)?,
        _ => String::new(),
    };
    let seller = door.sender(&headers, &key).await?;
    // Nor for an item that can't take a photo.
    selling::get(&door.pool, seller, &id)
        .await
        .map_err(|refusal| door.refusal(refusal, "/seller"))?;
    let upload = match form.next_field().await.map_err(broken)? {
        Some(field) if field.name() == Some("photo") => field.bytes().await.map_err(broken)?,
        _ => Default::default(),
    };
    if upload.is_empty() {
        return Err(door.bad_photo("Choose a photo first.", &id));
    }
    let saved = {
        let _turn = door.photo_desk.acquire().await.expect("the desk never closes");
        tokio::task::spawn_blocking(move || photo::resave(&upload)).await
    };
    let saved = match saved {
        Ok(saved) => saved.map_err(|text| door.bad_photo(text, &id))?,
        Err(cause) => {
            tracing::error!(%cause, "re-saving a photo failed");
            return Err(door.bad_photo("We can't read this file. Use another photo.", &id));
        }
    };
    selling::set_photo(&door.pool, seller, &id, &saved)
        .await
        .map_err(|refusal| door.refusal(refusal, &page_of(&id)))?;
    Ok(Redirect::to(&page_of(&id)).into_response())
}

#[derive(Deserialize)]
struct LinkForm {
    form_key: String,
    /// The version on the page, so the seller confirms the link and total they saw.
    version: i32,
    #[serde(default)]
    amount: bool,
    #[serde(default)]
    mine: bool,
    #[serde(default)]
    once: bool,
}

async fn confirm_link(
    State(door): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<LinkForm>,
) -> Reply {
    let seller = door.sender(&headers, &form.form_key).await?;
    let result = if form.amount && form.mine && form.once {
        selling::confirm_link(&door.pool, seller, &id, form.version).await
    } else {
        Err(Refusal::Because(
            "Check all three points and tick each one.".into(),
        ))
    };
    result.map_err(|refusal| door.refusal(refusal, &page_of(&id)))?;
    Ok(Redirect::to(&page_of(&id)).into_response())
}

#[derive(Deserialize)]
struct PaymentForm {
    form_key: String,
    answer: String,
    #[serde(default)]
    seen: bool,
}

async fn check_payment(
    State(door): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<PaymentForm>,
) -> Reply {
    let seller = door.sender(&headers, &form.form_key).await?;
    let result = match (form.answer.as_str(), form.seen) {
        ("paid", true) => selling::confirm_payment(&door.pool, seller, &id, true).await,
        ("not-paid", _) => selling::confirm_payment(&door.pool, seller, &id, false).await,
        _ => Err(Refusal::Because(
            "Look for the money in your own account first, then tick the box.".into(),
        )),
    };
    result.map_err(|refusal| door.refusal(refusal, &page_of(&id)))?;
    Ok(Redirect::to(&page_of(&id)).into_response())
}

/// The skill, packed the way AI apps take it.
async fn skill() -> Response {
    let mut file = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let packed = file
        .start_file("selling-on-good-turn/SKILL.md", options)
        .and_then(|()| Ok(file.write_all(SKILL.as_bytes())?))
        .and_then(|()| file.finish())
        .expect("writing to memory does not fail");
    let headers = [
        (header::CONTENT_TYPE, "application/zip"),
        (
            header::CONTENT_DISPOSITION,
            r#"attachment; filename="selling-on-good-turn.zip""#,
        ),
    ];
    (headers, packed.into_inner()).into_response()
}

async fn style() -> impl IntoResponse {
    let headers = [
        (header::CONTENT_TYPE, "text/css; charset=utf-8"),
        (header::CACHE_CONTROL, "public, max-age=3600"),
    ];
    (headers, include_str!("pages/pages.css"))
}
