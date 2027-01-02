//! What a seller can do with their own store. Nothing here knows about HTTP
//! or agents. Every function starts from the signed-in seller, and reaches
//! only the store that seller owns.

mod payment_link;
mod rules;

use std::fmt;

use sqlx::{FromRow, PgConnection, PgPool, Postgres, Transaction};

use crate::catalog::Problem;
use rules::COLUMNS;
pub use rules::{Facts, Listing};

/// New stores start small. Counts what is on sale or being paid for.
pub const ON_SALE_MAX: i64 = 20;
const DRAFTS_MAX: i64 = 100;

/// A seller who has signed in. Only [`sign_in`] and `accounts` make one.
#[derive(Clone, Copy, Debug)]
pub struct Seller(pub(crate) i64);

#[derive(Debug)]
pub enum Refusal {
    /// The seller or their AI app can put this right.
    Because(String),
    Invalid(Vec<Problem>),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Refusal {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Because(message) => f.write_str(message),
            Self::Invalid(problems) => write!(f, "invalid listing: {problems:?}"),
            Self::Database(error) => write!(f, "database error: {error}"),
        }
    }
}

impl std::error::Error for Refusal {}

fn because<T>(message: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Because(message.into()))
}

#[derive(Clone, Debug, FromRow)]
pub struct Store {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub contact_email: Option<String>,
    pub returns_terms: Option<String>,
}

/// Finds or adds a seller by the sign-in provider's permanent id for them.
pub async fn sign_in(pool: &PgPool, provider: &str, subject: &str) -> Result<Seller, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO sellers (provider, subject) VALUES ($1, $2)
         ON CONFLICT (provider, subject) DO UPDATE SET provider = excluded.provider RETURNING id",
    )
    .bind(provider)
    .bind(subject)
    .fetch_one(pool)
    .await
    .map(Seller)
}

/// The one seller that `TEST_SELLER_TOKEN` stands for.
pub async fn test_seller(pool: &PgPool) -> Result<Seller, sqlx::Error> {
    sign_in(pool, "test", "test-seller").await
}

/// Opens the seller's store, or changes its details.
pub async fn update_store(
    pool: &PgPool,
    seller: Seller,
    name: &str,
    contact_email: &str,
    returns_terms: &str,
) -> Result<Store, Refusal> {
    let mut problems = Vec::new();
    let name = rules::text("name", name, 80, &mut problems).map(|n| n.replace('\n', " "));
    let returns = rules::text("returns_terms", returns_terms, 1000, &mut problems);
    let email = contact_email.trim();
    if name.is_none() {
        problems.push(Problem::new("name", "Give the store a name."));
    }
    if returns.is_none() {
        problems.push(Problem::new(
            "returns_terms",
            "Say when a buyer can send an item back.",
        ));
    }
    if !looks_like_email(email) {
        problems.push(Problem::new(
            "contact_email",
            "Give an email address, such as shop@example.com.",
        ));
    }
    let (Some(name), Some(returns), true) = (name, returns, problems.is_empty()) else {
        return Err(Refusal::Invalid(problems));
    };

    let mut tx = pool.begin().await?;
    // Two first calls at once would otherwise both try to open a store.
    sqlx::query("SELECT id FROM sellers WHERE id = $1 FOR UPDATE")
        .bind(seller.0)
        .execute(&mut *tx)
        .await?;
    let slug = match find_store(&mut tx, seller).await? {
        Some(store) => {
            open(&store)?;
            if store.status != "draft" && store.name != name {
                return because(
                    "Good Turn has already checked this store under its name, so the name can't change here. \
                     The other details can.",
                );
            }
            store.slug
        }
        None => new_slug(&mut tx, seller, &name).await?,
    };
    sqlx::query("UPDATE stores SET name = $2, contact_email = $3, returns_terms = $4 WHERE slug = $1")
        .bind(&slug)
        .bind(&name)
        .bind(email)
        .bind(&returns)
        .execute(&mut *tx)
        .await?;
    let store = own_store(&mut tx, seller).await?;
    tx.commit().await?;
    Ok(store)
}

/// How many items a store has in one status.
#[derive(Clone, Debug, FromRow)]
pub struct Tally {
    pub status: String,
    pub items: i64,
}

pub async fn overview(pool: &PgPool, seller: Seller) -> Result<(Store, Vec<Tally>), Refusal> {
    let mut connection = pool.acquire().await?;
    let Some(store) = find_store(&mut connection, seller).await? else {
        return because(NO_STORE);
    };
    let tally =
        sqlx::query_as("SELECT status, count(*) AS items FROM items WHERE store_slug = $1 GROUP BY 1")
            .bind(&store.slug)
            .fetch_all(&mut *connection)
            .await?;
    Ok((store, tally))
}

/// The most a list of items holds. Only a store with many sales has more.
pub const LIST_MAX: i64 = 200;

/// The seller's own items in one status, newest first.
pub async fn list(pool: &PgPool, seller: Seller, status: &str) -> Result<Vec<Listing>, Refusal> {
    let mut connection = pool.acquire().await?;
    let Some(store) = find_store(&mut connection, seller).await? else {
        return because(NO_STORE);
    };
    let listings = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM items WHERE store_slug = $1 AND status = $2 ORDER BY id DESC LIMIT {LIST_MAX}"
    )))
    .bind(&store.slug)
    .bind(status)
    .fetch_all(&mut *connection)
    .await?;
    Ok(listings)
}

/// Starts a listing. The reference is the seller's own name for the item in
/// this store. Sending the same one again returns the item it already made.
pub async fn draft(pool: &PgPool, seller: Seller, reference: &str, facts: Facts) -> Result<Listing, Refusal> {
    let mut tx = pool.begin().await?;
    let store = own_store(&mut tx, seller).await?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if reference.is_empty() || reference.len() > 60 || !reference.bytes().all(plain) {
        let message = "Use 1 to 60 letters, digits and hyphens, such as brown-boots.";
        return Err(Refusal::Invalid(vec![Problem::new("reference", message)]));
    }
    let made: Option<Listing> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM items WHERE store_slug = $1 AND sku = $2"
    )))
    .bind(&store.slug)
    .bind(reference)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(listing) = made {
        return Ok(listing);
    }
    if count(&mut tx, &store, &["draft"]).await? >= DRAFTS_MAX {
        return because(format!(
            "This store already has {DRAFTS_MAX} drafts. Finish some of them first."
        ));
    }
    if facts.title.is_none() {
        return Err(Refusal::Invalid(vec![Problem::new(
            "title",
            "Say what the item is.",
        )]));
    }
    // The title stands in until the real one has been checked, just below.
    let blank: Listing = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO items (store_slug, sku, title, description) VALUES ($1, $2, '-', '')
         RETURNING {COLUMNS}"
    )))
    .bind(&store.slug)
    .bind(reference)
    .fetch_one(&mut *tx)
    .await?;
    let mut listing = blank;
    let problems = listing.apply(facts);
    if !problems.is_empty() {
        return Err(Refusal::Invalid(problems));
    }
    save(&mut tx, seller, "draft", None, &mut listing).await?;
    tx.commit().await?;
    Ok(listing)
}

/// Changes a listing. A new price, postage cost or payment link takes an item
/// off sale until the owner has confirmed the new link.
pub async fn update(pool: &PgPool, seller: Seller, id: &str, facts: Facts) -> Result<Listing, Refusal> {
    let mut tx = pool.begin().await?;
    let (_, before) = own_listing(&mut tx, seller, id).await?;
    still_open(&before)?;
    let mut listing = before.clone();
    let mut problems = listing.apply(facts);
    if listing.status == "available" {
        if listing.payment_link_confirmed {
            problems.extend(listing.missing());
        } else {
            listing.status = "draft".into();
        }
    }
    if !problems.is_empty() {
        return Err(Refusal::Invalid(problems));
    }
    save(&mut tx, seller, "update", Some(&before), &mut listing).await?;
    tx.commit().await?;
    Ok(listing)
}

/// One of the seller's own items.
pub async fn get(pool: &PgPool, seller: Seller, id: &str) -> Result<Listing, Refusal> {
    let mut tx = pool.begin().await?;
    Ok(own_listing(&mut tx, seller, id).await?.1)
}

/// Gives an item its photo, in place of any earlier one. The photo has been
/// through [`crate::photo::resave`]. Only the signed-in pages use this.
pub async fn set_photo(pool: &PgPool, seller: Seller, id: &str, photo: &[u8]) -> Result<Listing, Refusal> {
    let mut tx = pool.begin().await?;
    let (_, before) = own_listing(&mut tx, seller, id).await?;
    still_open(&before)?;
    let name: String = sqlx::query_scalar(
        "INSERT INTO photos (name, item_id, image)
         VALUES (replace(gen_random_uuid()::text, '-', '') || '.jpg', $1, $2)
         ON CONFLICT (item_id) DO UPDATE SET name = excluded.name, image = excluded.image
         RETURNING name",
    )
    .bind(before.id)
    .bind(photo)
    .fetch_one(&mut *tx)
    .await?;
    let mut listing = Listing {
        photo: Some(name),
        ..before.clone()
    };
    save(&mut tx, seller, "photo", Some(&before), &mut listing).await?;
    tx.commit().await?;
    Ok(listing)
}

/// Records that the owner has checked the payment link themselves. An AI app
/// has no tool for this: only the signed-in pages use it.
pub async fn confirm_link(pool: &PgPool, seller: Seller, id: &str, version: i32) -> Result<Listing, Refusal> {
    let mut tx = pool.begin().await?;
    let (_, before) = own_listing(&mut tx, seller, id).await?;
    still_open(&before)?;
    if before.version != version {
        return because(
            "This item has changed since you opened the page. Look at it again, then confirm the link.",
        );
    }
    if before.payment_link.is_none() || before.price_minor.is_none() || before.postage_minor.is_none() {
        return because("This item needs a price, a postage cost and a payment link first.");
    }
    let mut listing = Listing {
        payment_link_confirmed: true,
        ..before.clone()
    };
    save(&mut tx, seller, "confirm_link", Some(&before), &mut listing).await?;
    tx.commit().await?;
    Ok(listing)
}

/// A photo that a seller uploaded.
pub async fn photo(pool: &PgPool, name: &str) -> Result<Option<Vec<u8>>, sqlx::Error> {
    sqlx::query_scalar("SELECT image FROM photos WHERE name = $1")
        .bind(name)
        .fetch_optional(pool)
        .await
}

/// Puts a finished draft on sale, if it is still the version the seller was shown.
pub async fn publish(
    pool: &PgPool,
    seller: Seller,
    id: &str,
    version: i32,
) -> Result<(Store, Listing), Refusal> {
    let mut tx = pool.begin().await?;
    let (store, before) = own_listing(&mut tx, seller, id).await?;
    // The answer to a first call may have been lost on the way.
    if before.status == "available" && before.version == version.saturating_add(1) {
        return Ok((store, before));
    }
    if before.status != "draft" {
        return because(format!("This item is not a draft. It is {}.", before.status));
    }
    if before.version != version {
        return because(format!(
            "This draft has changed. It is now version {}. Show it to the seller again before you publish it.",
            before.version
        ));
    }
    let missing = before.missing();
    if !missing.is_empty() {
        return Err(Refusal::Invalid(missing));
    }
    if count(&mut tx, &store, &["available", "held"]).await? >= ON_SALE_MAX {
        return because(format!(
            "A new store can have {ON_SALE_MAX} items on sale at once."
        ));
    }
    let mut listing = Listing {
        status: "available".into(),
        ..before.clone()
    };
    save(&mut tx, seller, "publish", Some(&before), &mut listing).await?;
    // A listing is new once. Taking it down and putting it back does not move it up again.
    sqlx::query(
        "UPDATE items SET created_at = CASE WHEN confirmed_at IS NULL THEN now() ELSE created_at END,
                          confirmed_at = now() WHERE id = $1",
    )
    .bind(listing.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((store, listing))
}

/// Takes an item off sale. It stays as a draft.
pub async fn withdraw(pool: &PgPool, seller: Seller, id: &str) -> Result<Listing, Refusal> {
    change_status(
        pool,
        seller,
        id,
        "withdraw",
        "available",
        "draft",
        |status| match status {
            "draft" => "This item is not on sale.",
            "held" => "Someone is paying for this item, so it can't be taken down now.",
            _ => "This item has sold.",
        },
    )
    .await
}

/// The seller's answer to "has the money arrived?".
pub async fn confirm_payment(
    pool: &PgPool,
    seller: Seller,
    id: &str,
    received: bool,
) -> Result<Listing, Refusal> {
    let to = if received { "sold" } else { "available" };
    change_status(
        pool,
        seller,
        id,
        "confirm_payment",
        "held",
        to,
        |status| match status {
            "sold" => "This item is already marked as sold.",
            _ => "Nobody is paying for this item, so there is no payment to confirm.",
        },
    )
    .await
}

async fn change_status(
    pool: &PgPool,
    seller: Seller,
    id: &str,
    action: &str,
    from: &str,
    to: &str,
    otherwise: impl Fn(&str) -> &'static str,
) -> Result<Listing, Refusal> {
    let mut tx = pool.begin().await?;
    let (_, before) = own_listing(&mut tx, seller, id).await?;
    if before.status != from {
        return because(otherwise(&before.status));
    }
    let mut listing = Listing {
        status: to.into(),
        ..before.clone()
    };
    save(&mut tx, seller, action, Some(&before), &mut listing).await?;
    tx.commit().await?;
    Ok(listing)
}

/// For Good Turn's staff, after they have checked a store.
pub async fn set_store_status(pool: &PgPool, slug: &str, status: &str) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("UPDATE stores SET status = $2 WHERE slug = $1")
        .bind(slug)
        .bind(status)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// For Good Turn's staff, when a seller confirmed a payment by mistake. The
/// item becomes a draft, so the seller looks at it before it is on sale again.
pub async fn undo_sale(pool: &PgPool, id: &str) -> Result<Listing, Refusal> {
    let owner: Option<i64> = sqlx::query_scalar(
        "SELECT s.seller_id FROM items i JOIN stores s ON s.slug = i.store_slug
         WHERE i.public_id = $1 AND s.seller_id IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(owner) = owner else {
        return because("No seller has an item with that id.");
    };
    change_status(
        pool,
        Seller(owner),
        id,
        "staff_undo_sale",
        "sold",
        "draft",
        |_| "This item is not marked as sold.",
    )
    .await
}

const NO_STORE: &str = "This seller has no store yet. Use update_store first.";

async fn find_store(connection: &mut PgConnection, seller: Seller) -> Result<Option<Store>, sqlx::Error> {
    sqlx::query_as(
        "SELECT slug, name, status, contact_email, returns_terms FROM stores WHERE seller_id = $1 FOR UPDATE",
    )
    .bind(seller.0)
    .fetch_optional(connection)
    .await
}

fn open(store: &Store) -> Result<(), Refusal> {
    match store.status.as_str() {
        "closed" => because("Good Turn has removed this store, so it can't be changed."),
        _ => Ok(()),
    }
}

fn still_open(listing: &Listing) -> Result<(), Refusal> {
    match listing.status.as_str() {
        "held" => because("Someone is paying for this item, so it can't be changed now."),
        "sold" => because("This item has sold, so it can't be changed."),
        _ => Ok(()),
    }
}

/// The seller's store, locked until the change is done, so changes to one store happen in turn.
async fn own_store(tx: &mut Transaction<'_, Postgres>, seller: Seller) -> Result<Store, Refusal> {
    let Some(store) = find_store(tx, seller).await? else {
        return because(NO_STORE);
    };
    open(&store)?;
    Ok(store)
}

/// The only way to reach a listing by its id. Another seller's listing does not exist here.
async fn own_listing(
    tx: &mut Transaction<'_, Postgres>,
    seller: Seller,
    id: &str,
) -> Result<(Store, Listing), Refusal> {
    let store = own_store(tx, seller).await?;
    let listing = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM items WHERE store_slug = $1 AND public_id = $2 FOR UPDATE"
    )))
    .bind(&store.slug)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    match listing {
        Some(listing) => Ok((store, listing)),
        None => because("This store has no item with that id."),
    }
}

async fn count(connection: &mut PgConnection, store: &Store, statuses: &[&str]) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM items WHERE store_slug = $1 AND status = ANY($2)")
        .bind(&store.slug)
        .bind(statuses)
        .fetch_one(connection)
        .await
}

/// Writes the whole listing, and records what it was before.
async fn save(
    tx: &mut Transaction<'_, Postgres>,
    seller: Seller,
    action: &str,
    before: Option<&Listing>,
    listing: &mut Listing,
) -> Result<(), Refusal> {
    listing.version += i32::from(before.is_some());
    let saved = sqlx::query(
        "UPDATE items SET status = $2, title = $3, description = $4, category = $5, condition = $6,
             price_minor = $7, postage_minor = $8, size = $9, measurements = $10, faults = $11,
             no_known_faults = $12, unknowns = $13, source = $14, payment_link = $15,
             payment_link_confirmed = $16, version = $17, photo = $18
         WHERE id = $1",
    )
    .bind(listing.id)
    .bind(&listing.status)
    .bind(&listing.title)
    .bind(&listing.description)
    .bind(&listing.category)
    .bind(&listing.condition)
    .bind(listing.price_minor)
    .bind(listing.postage_minor)
    .bind(&listing.size)
    .bind(&listing.measurements)
    .bind(&listing.faults)
    .bind(listing.no_known_faults)
    .bind(&listing.unknowns)
    .bind(&listing.source)
    .bind(&listing.payment_link)
    .bind(listing.payment_link_confirmed)
    .bind(listing.version)
    .bind(&listing.photo)
    .execute(&mut **tx)
    .await;
    if let Err(error) = saved {
        let constraint = error.as_database_error().and_then(|e| e.constraint());
        return Err(match constraint {
            Some("items_category_fkey") => Refusal::Invalid(vec![Problem::new(
                "category",
                "Use one of: clothes-accessories, home-decoration, tech-gadgets, bath-beauty.",
            )]),
            Some("items_payment_link") => Refusal::Invalid(vec![Problem::new(
                "payment_link",
                "Another item already uses this link. Each item needs its own.",
            )]),
            _ => error.into(),
        });
    }
    sqlx::query(
        "INSERT INTO listing_changes (item_id, seller_id, action, before) VALUES ($1, $2, $3, $4::jsonb)",
    )
    .bind(listing.id)
    .bind(seller.0)
    .bind(action)
    .bind(before.map(|b| serde_json::to_string(b).expect("a listing is plain data")))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A short name for web addresses, from the store's own name. A taken one gets a random ending.
async fn new_slug(
    tx: &mut Transaction<'_, Postgres>,
    seller: Seller,
    name: &str,
) -> Result<String, sqlx::Error> {
    let words: Vec<String> = name
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let mut slug: String = words.join("-").chars().take(40).collect();
    slug.truncate(slug.trim_end_matches('-').len());
    if slug.is_empty() {
        slug = "store".into();
    }
    sqlx::query_scalar(
        "INSERT INTO stores (slug, name, seller_id)
         SELECT CASE WHEN EXISTS (SELECT FROM stores WHERE slug = $1)
                     THEN $1 || '-' || substr(md5(gen_random_uuid()::text), 1, 8) ELSE $1 END, $2, $3
         RETURNING slug",
    )
    .bind(slug)
    .bind(name)
    .bind(seller.0)
    .fetch_one(&mut **tx)
    .await
}

/// Catches slips only. Whether the address works is known once someone writes to it.
fn looks_like_email(email: &str) -> bool {
    let plain = |c: char| c.is_ascii_graphic() && !"<>()[],;:\\\"".contains(c);
    email.len() <= 254
        && email.chars().all(plain)
        && email.split_once('@').is_some_and(|(name, host)| {
            !name.is_empty()
                && !host.contains('@')
                && host.contains('.')
                && !host.starts_with('.')
                && !host.ends_with('.')
        })
}
