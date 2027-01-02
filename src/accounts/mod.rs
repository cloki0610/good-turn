//! Who a seller is, which browsers they are signed in to, and which AI apps
//! they have let into their store.

pub mod apps;
pub mod google;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};

use crate::selling::Seller;

pub const SESSION_HOURS: i32 = 12;
pub const SIGN_IN_MINUTES: i32 = 10;
pub const ACCESS_SECONDS: i32 = 3600;
const CODE_SECONDS: i32 = 120;
const REFRESH_DAYS: i32 = 90;

/// 256 random bits, as text that is safe in a web address.
pub fn secret() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret).to_vec()
}

/// The S256 form of a PKCE verifier.
pub fn challenge(verifier: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// What a sign-in needs to remember while the seller is at Google.
#[derive(Debug, FromRow)]
pub struct SignIn {
    pub nonce: String,
    pub verifier: String,
    /// Where on this site to go afterwards.
    pub return_to: String,
}

pub async fn remember_sign_in(pool: &PgPool, state: &str, sign_in: &SignIn) -> Result<(), sqlx::Error> {
    for table in ["sign_ins", "web_sessions"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE expires_at < now()"
        )))
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "INSERT INTO sign_ins (state_hash, nonce, verifier, return_to, expires_at)
         VALUES ($1, $2, $3, $4, now() + make_interval(mins => $5))",
    )
    .bind(hash(state))
    .bind(&sign_in.nonce)
    .bind(&sign_in.verifier)
    .bind(&sign_in.return_to)
    .bind(SIGN_IN_MINUTES)
    .execute(pool)
    .await?;
    Ok(())
}

/// Works once for each state.
pub async fn take_sign_in(pool: &PgPool, state: &str) -> Result<Option<SignIn>, sqlx::Error> {
    sqlx::query_as(
        "DELETE FROM sign_ins WHERE state_hash = $1 AND expires_at > now() RETURNING nonce, verifier, return_to",
    )
    .bind(hash(state))
    .fetch_optional(pool)
    .await
}

pub async fn open_session(pool: &PgPool, seller: Seller) -> Result<String, sqlx::Error> {
    let token = secret();
    sqlx::query(
        "INSERT INTO web_sessions (token_hash, seller_id, expires_at)
         VALUES ($1, $2, now() + make_interval(hours => $3))",
    )
    .bind(hash(&token))
    .bind(seller.0)
    .bind(SESSION_HOURS)
    .execute(pool)
    .await?;
    Ok(token)
}

pub async fn session(pool: &PgPool, token: &str) -> Result<Option<Seller>, sqlx::Error> {
    let id =
        sqlx::query_scalar("SELECT seller_id FROM web_sessions WHERE token_hash = $1 AND expires_at > now()")
            .bind(hash(token))
            .fetch_optional(pool)
            .await?;
    Ok(id.map(Seller))
}

pub async fn close_session(pool: &PgPool, token: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM web_sessions WHERE token_hash = $1")
        .bind(hash(token))
        .execute(pool)
        .await?;
    Ok(())
}

/// What an AI app asked for, once it has been checked.
pub struct Approval<'a> {
    pub client_id: &'a str,
    pub app_name: &'a str,
    pub redirect_uri: &'a str,
    pub code_challenge: &'a str,
}

/// Records the seller's yes, and returns the code the app trades for its tokens.
pub async fn approve(pool: &PgPool, seller: Seller, approval: Approval<'_>) -> Result<String, sqlx::Error> {
    sqlx::query("DELETE FROM app_access WHERE coalesce(refresh_expires_at, code_expires_at) < now()")
        .execute(pool)
        .await?;
    let code = secret();
    sqlx::query(
        "INSERT INTO app_access (seller_id, client_id, app_name, redirect_uri, code_hash, code_challenge, code_expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7))",
    )
    .bind(seller.0)
    .bind(approval.client_id)
    .bind(approval.app_name)
    .bind(approval.redirect_uri)
    .bind(hash(&code))
    .bind(approval.code_challenge)
    .bind(f64::from(CODE_SECONDS))
    .execute(pool)
    .await?;
    Ok(code)
}

pub struct Tokens {
    pub access: String,
    pub refresh: String,
}

#[derive(FromRow)]
struct Held {
    id: i64,
    /// The app showed something that was already used.
    spent: bool,
    matches: bool,
}

/// Trades a code for tokens. `None` means the code is no good, for whatever reason.
pub async fn redeem_code(
    pool: &PgPool,
    client_id: &str,
    code: &str,
    redirect_uri: Option<&str>,
    verifier: &str,
) -> Result<Option<Tokens>, sqlx::Error> {
    issue(
        pool,
        sqlx::query_as(
            "SELECT id, refresh_hash IS NOT NULL AS spent,
                    code_expires_at > now() AND client_id = $2 AND code_challenge = $3
                        AND redirect_uri = coalesce($4, redirect_uri) AS matches
             FROM app_access WHERE code_hash = $1 FOR UPDATE",
        )
        .bind(hash(code))
        .bind(client_id)
        .bind(challenge(verifier))
        .bind(redirect_uri),
    )
    .await
}

/// Trades a refresh token for new tokens. Each one works once.
pub async fn refresh(pool: &PgPool, client_id: &str, token: &str) -> Result<Option<Tokens>, sqlx::Error> {
    issue(
        pool,
        sqlx::query_as(
            "SELECT id, refresh_hash IS DISTINCT FROM $1 AS spent,
                    refresh_expires_at > now() AND client_id = $2 AS matches
             FROM app_access WHERE refresh_hash = $1 OR spent_refresh_hash = $1 FOR UPDATE",
        )
        .bind(hash(token))
        .bind(client_id),
    )
    .await
}

type Lookup<'q> = sqlx::query::QueryAs<'q, sqlx::Postgres, Held, sqlx::postgres::PgArguments>;

async fn issue(pool: &PgPool, lookup: Lookup<'_>) -> Result<Option<Tokens>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(held) = lookup.fetch_optional(&mut *tx).await? else {
        return Ok(None);
    };
    if held.spent {
        // Two parties hold the same secret, and we can't tell which one is the app. End it for both.
        sqlx::query("DELETE FROM app_access WHERE id = $1")
            .bind(held.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(None);
    }
    if !held.matches {
        return Ok(None);
    }
    let tokens = Tokens {
        access: secret(),
        refresh: secret(),
    };
    sqlx::query(
        "UPDATE app_access SET access_hash = $2, access_expires_at = now() + make_interval(secs => $3),
             spent_refresh_hash = refresh_hash, refresh_hash = $4,
             refresh_expires_at = now() + make_interval(days => $5)
         WHERE id = $1",
    )
    .bind(held.id)
    .bind(hash(&tokens.access))
    .bind(f64::from(ACCESS_SECONDS))
    .bind(hash(&tokens.refresh))
    .bind(REFRESH_DAYS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(tokens))
}

/// The seller an AI app works for.
pub async fn app_seller(pool: &PgPool, access: &str) -> Result<Option<Seller>, sqlx::Error> {
    let id = sqlx::query_scalar(
        "SELECT seller_id FROM app_access WHERE access_hash = $1 AND access_expires_at > now()",
    )
    .bind(hash(access))
    .fetch_optional(pool)
    .await?;
    Ok(id.map(Seller))
}

#[derive(Debug, FromRow)]
pub struct ConnectedApp {
    pub id: i64,
    pub app_name: String,
    pub approved_at: DateTime<Utc>,
}

pub async fn connected_apps(pool: &PgPool, seller: Seller) -> Result<Vec<ConnectedApp>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, app_name, approved_at FROM app_access
         WHERE seller_id = $1 AND refresh_expires_at > now() ORDER BY id DESC",
    )
    .bind(seller.0)
    .fetch_all(pool)
    .await
}

pub async fn disconnect(pool: &PgPool, seller: Seller, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM app_access WHERE id = $1 AND seller_id = $2")
        .bind(id)
        .bind(seller.0)
        .execute(pool)
        .await?;
    Ok(())
}
