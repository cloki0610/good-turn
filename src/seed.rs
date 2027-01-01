//! Loads the categories, Good Turn's own store and its sample stock.

use serde::Deserialize;
use sqlx::PgPool;

/// Short name and label, in the order the shop lists them.
const CATEGORIES: [(&str, &str); 4] = [
    ("clothes-accessories", "Clothes & accessories"),
    ("home-decoration", "Home & decoration"),
    ("tech-gadgets", "Tech & gadgets"),
    ("bath-beauty", "Bath & beauty"),
];

#[derive(Deserialize)]
struct SampleItem {
    sku: String,
    title: String,
    description: String,
    price_minor: i64,
    postage_minor: Option<i64>,
    category: String,
    condition: Option<String>,
    size: Option<String>,
    measurements: Option<String>,
    faults: Vec<String>,
    unknowns: Vec<String>,
    photo: String,
}

/// Safe to run again: items are matched by SKU, and an item's status is left alone.
pub async fn sample_stock(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let items: Vec<SampleItem> = serde_json::from_str(include_str!("../sample/items.json"))
        .expect("the sample stock is part of the program, and a test loads it");

    let mut tx = pool.begin().await?;
    for (position, (slug, name)) in (1..).zip(CATEGORIES) {
        sqlx::query(
            "INSERT INTO categories (slug, name, position) VALUES ($1, $2, $3)
             ON CONFLICT (slug) DO UPDATE SET name = excluded.name, position = excluded.position",
        )
        .bind(slug)
        .bind(name)
        .bind(position)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO stores (slug, name, status) VALUES ('good-turn', 'Good Turn', 'live')
         ON CONFLICT (slug) DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    for (position, item) in items.iter().enumerate() {
        sqlx::query(
            "INSERT INTO items (store_slug, sku, category, status, title, description, price_minor,
                                condition, size, measurements, faults, unknowns, photo, postage_minor, created_at)
             VALUES ('good-turn', $1, $2, 'available', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                     now() + $13 * interval '1 millisecond')
             ON CONFLICT (store_slug, sku) DO UPDATE SET
                 category = excluded.category, title = excluded.title,
                 description = excluded.description, price_minor = excluded.price_minor,
                 condition = excluded.condition, size = excluded.size,
                 measurements = excluded.measurements, faults = excluded.faults,
                 unknowns = excluded.unknowns, photo = excluded.photo,
                 postage_minor = excluded.postage_minor",
        )
        .bind(&item.sku)
        .bind(&item.category)
        .bind(&item.title)
        .bind(&item.description)
        .bind(item.price_minor)
        .bind(&item.condition)
        .bind(&item.size)
        .bind(&item.measurements)
        .bind(&item.faults)
        .bind(&item.unknowns)
        .bind(&item.photo)
        .bind(item.postage_minor)
        .bind(position as i32)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(items.len())
}
