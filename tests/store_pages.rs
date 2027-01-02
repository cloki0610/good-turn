//! The website pages where a seller adds a photo, confirms a payment link and checks a payment.

use std::io::Cursor;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use good_turn::{
    accounts,
    config::Config,
    seed,
    selling::{self, Facts, Listing, Seller},
    web,
};
use image::{ImageFormat, Rgb, RgbImage};
use sqlx::PgPool;
use tower::ServiceExt;
use url::form_urlencoded;

const TOKEN: &str = "a-long-test-token";

/// One seller's browser, signed in.
struct Browser {
    app: Router,
    cookie: String,
}

struct Page {
    status: StatusCode,
    to: String,
    body: Vec<u8>,
}

impl Page {
    fn text(&self) -> String {
        // As a browser reads it.
        String::from_utf8_lossy(&self.body).replace("&#x2f;", "/")
    }

    fn field(&self, name: &str) -> String {
        let text = self.text();
        let mark = format!(r#"name="{name}" value=""#);
        let start = text.find(&mark).expect(&text) + mark.len();
        text[start..].split('"').next().unwrap().to_owned()
    }
}

impl Browser {
    async fn new(pool: &PgPool, seller: Seller) -> Self {
        let config = Config {
            test_seller_token: Some(TOKEN.into()),
            ..Default::default()
        };
        let session = accounts::open_session(pool, seller).await.unwrap();
        Self {
            app: web::app(pool.clone(), config),
            cookie: format!("gt_session={session}"),
        }
    }

    async fn send(&self, request: axum::http::request::Builder, body: impl Into<Body>) -> Page {
        let request = request.header("host", "localhost").header("cookie", &self.cookie);
        let response = self
            .app
            .clone()
            .oneshot(request.body(body.into()).unwrap())
            .await
            .unwrap();
        let to = response.headers().get(header::LOCATION);
        Page {
            status: response.status(),
            to: to.map_or("", |to| to.to_str().unwrap()).to_owned(),
            body: to_bytes(response.into_body(), 1 << 24).await.unwrap().to_vec(),
        }
    }

    async fn get(&self, path: &str) -> Page {
        self.send(Request::get(path), "").await
    }

    async fn post(&self, path: &str, fields: &[(&str, &str)]) -> Page {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let request = Request::post(path).header("content-type", "application/x-www-form-urlencoded");
        self.send(request, body).await
    }

    async fn upload(&self, id: &str, key: &str, photo: &[u8]) -> Page {
        let mut body =
            format!("--x\r\nContent-Disposition: form-data; name=\"form_key\"\r\n\r\n{key}\r\n--x\r\n")
                .into_bytes();
        body.extend(b"Content-Disposition: form-data; name=\"photo\"; filename=\"a.jpg\"\r\n\r\n");
        body.extend(photo);
        body.extend(b"\r\n--x--\r\n");
        let request = Request::post(format!("/seller/items/{id}/photo"))
            .header("content-type", "multipart/form-data; boundary=x");
        self.send(request, body).await
    }
}

fn a_photo(shade: u8) -> Vec<u8> {
    let mut file = Cursor::new(Vec::new());
    RgbImage::from_pixel(320, 320, Rgb([shade; 3]))
        .write_to(&mut file, ImageFormat::Png)
        .unwrap();
    file.into_inner()
}

async fn open_store(pool: &PgPool, subject: &str) -> Seller {
    let seller = selling::sign_in(pool, "test", subject).await.unwrap();
    selling::update_store(pool, seller, "Attic finds", "shop@example.com", "14 days.")
        .await
        .unwrap();
    seller
}

async fn boots(pool: &PgPool, seller: Seller) -> Listing {
    let facts = Facts {
        title: Some("Boots <b>UK 6</b>".into()),
        description: Some("Leather boots.".into()),
        category: Some("clothes-accessories".into()),
        condition: Some("good".into()),
        price: Some(20.0),
        postage: Some(4.5),
        no_known_faults: Some(true),
        source: Some("Bought new by the seller".into()),
        payment_link: Some("https://buy.stripe.com/boots".into()),
        ..Default::default()
    };
    selling::draft(pool, seller, "boots", facts).await.unwrap()
}

#[sqlx::test]
async fn a_seller_finishes_an_item_on_its_page(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = open_store(&pool, "a").await;
    let id = boots(&pool, seller).await.public_id;
    let browser = Browser::new(&pool, seller).await;
    let here = format!("/seller/items/{id}");

    assert!(browser.get("/seller").await.text().contains("Add a photo"));
    let page = browser.get(&here).await;
    assert!(page.text().contains("£24.50") && page.text().contains("&lt;b&gt;UK 6"));
    let (key, version) = (page.field("form_key"), page.field("version"));

    let added = browser.upload(&id, &key, &a_photo(10)).await;
    assert_eq!((added.status, &*added.to), (StatusCode::SEE_OTHER, &*here));
    let name = |listing: Listing| listing.photo.unwrap();
    let first = name(selling::get(&pool, seller, &id).await.unwrap());
    let shown = browser.get(&format!("/photos/{first}")).await;
    assert!(image::load_from_memory_with_format(&shown.body, ImageFormat::Jpeg).is_ok());

    // The page was open before the photo changed the item.
    let link = format!("{here}/payment-link");
    let ticks = |version| {
        [
            ("form_key", &*key),
            ("version", version),
            ("amount", "true"),
            ("mine", "true"),
            ("once", "true"),
        ]
    };
    assert_eq!(
        browser.post(&link, &ticks(&version)).await.status,
        StatusCode::CONFLICT
    );
    let version = browser.get(&here).await.field("version");
    assert_eq!(
        browser.post(&link, &ticks(&version)[..4]).await.status,
        StatusCode::CONFLICT
    );
    assert!(
        !selling::get(&pool, seller, &id)
            .await
            .unwrap()
            .payment_link_confirmed
    );
    assert_eq!(
        browser.post(&link, &ticks(&version)).await.status,
        StatusCode::SEE_OTHER
    );

    assert!(browser.get(&here).await.text().contains("ready"));
    let listing = selling::get(&pool, seller, &id).await.unwrap();
    selling::publish(&pool, seller, &id, listing.version)
        .await
        .unwrap();

    // A new photo replaces the old one, and the item stays on sale.
    browser.upload(&id, &key, &a_photo(200)).await;
    let listing = selling::get(&pool, seller, &id).await.unwrap();
    assert_eq!(listing.status, "available");
    assert_ne!(name(listing), first);
    assert_eq!(
        browser.get(&format!("/photos/{first}")).await.status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
async fn a_payment_needs_the_sellers_own_word(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let seller = open_store(&pool, "a").await;
    let id = boots(&pool, seller).await.public_id;
    let browser = Browser::new(&pool, seller).await;
    let here = format!("/seller/items/{id}/payment");
    let hold = || async {
        sqlx::query("UPDATE items SET status = 'held' WHERE public_id = $1")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap()
    };
    let status = || async { selling::get(&pool, seller, &id).await.unwrap().status };
    hold().await;
    let home = browser.get("/seller").await;
    assert!(home.text().contains("Payments to check"));
    let key = home.field("form_key");
    let (key, paid) = (("form_key", &*key), ("answer", "paid"));

    assert_eq!(
        browser.post(&here, &[key, paid]).await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        browser.upload(&id, key.1, &a_photo(1)).await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(status().await, "held");
    browser.post(&here, &[key, ("answer", "not-paid")]).await;
    assert_eq!(status().await, "available");
    hold().await;
    browser.post(&here, &[key, paid, ("seen", "true")]).await;
    assert_eq!(status().await, "sold");
}

#[sqlx::test]
async fn strangers_and_bad_files_change_nothing(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let (owner, other) = (open_store(&pool, "a").await, open_store(&pool, "b").await);
    let before = boots(&pool, owner).await;
    let id = &before.public_id;
    let (mine, theirs) = (Browser::new(&pool, owner).await, Browser::new(&pool, other).await);
    let here = format!("/seller/items/{id}");
    let key = theirs.get("/seller").await.field("form_key");

    assert!(!theirs.get(&here).await.text().contains("Boots"));
    assert_eq!(
        theirs.upload(id, &key, &a_photo(1)).await.status,
        StatusCode::CONFLICT
    );
    for (path, more) in [
        (
            "payment-link",
            &[
                ("version", "1"),
                ("amount", "true"),
                ("mine", "true"),
                ("once", "true"),
            ][..],
        ),
        ("payment", &[("answer", "not-paid")][..]),
    ] {
        let path = format!("{here}/{path}");
        let with = |key| [&[("form_key", key)], more].concat();
        assert_eq!(theirs.post(&path, &with(&key)).await.status, StatusCode::CONFLICT);
        // The owner's browser, but a form made by another site.
        assert_eq!(mine.post(&path, &with(&key)).await.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        mine.upload(id, &key, &a_photo(1)).await.status,
        StatusCode::FORBIDDEN
    );

    let key = mine.get("/seller").await.field("form_key");
    for bad in [&b""[..], b"not a photo", &vec![0; 15 * 1024 * 1024 + 70_000]] {
        let refused = mine.upload(id, &key, bad).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert!(refused.text().contains(&here));
    }
    let after = selling::get(&pool, owner, id).await.unwrap();
    assert_eq!((after.version, after.photo), (before.version, None));
}

#[sqlx::test]
async fn the_test_token_signs_a_browser_in(pool: PgPool) {
    seed::sample_stock(&pool).await.unwrap();
    let mut browser = Browser::new(&pool, open_store(&pool, "a").await).await;
    browser.cookie.clear();
    let page = browser.get("/seller/items/abc").await;
    assert_eq!(page.field("return_to"), "/seller/items/abc");
    for (token, to) in [("guess", "/seller"), (TOKEN, "https://evil.test")] {
        let refused = browser
            .post("/seller/sign-in/test", &[("token", token), ("return_to", to)])
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
    }
    let back = browser
        .post(
            "/seller/sign-in/test",
            &[("token", TOKEN), ("return_to", "/seller")],
        )
        .await;
    assert_eq!((back.status, &*back.to), (StatusCode::SEE_OTHER, "/seller"));
}

#[sqlx::test]
async fn the_skill_can_be_downloaded(pool: PgPool) {
    let browser = Browser::new(&pool, selling::sign_in(&pool, "test", "a").await.unwrap()).await;
    let file = browser.get("/seller/selling-on-good-turn.zip").await;
    let mut file = zip::ZipArchive::new(Cursor::new(file.body)).unwrap();
    let skill = std::io::read_to_string(file.by_name("selling-on-good-turn/SKILL.md").unwrap()).unwrap();
    assert!(skill.starts_with("---\nname: selling-on-good-turn\ndescription: "));
}
