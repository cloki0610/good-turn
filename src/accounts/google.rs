//! Sign-in with Google, by the OpenID Connect code flow.
//!
//! The ID token comes straight from Google over a checked TLS connection, in
//! answer to our client secret. OpenID Connect lets the connection vouch for
//! such a token in place of its signature (Core 1.0, section 3.1.3.7).

use std::fmt;

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use chrono::Utc;
use serde::Deserialize;
use url::Url;

use super::{SignIn, challenge};

#[derive(Clone)]
pub struct Google {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: String,
    pub token_url: String,
}

/// The secret stays out of logs.
impl fmt::Debug for Google {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Google")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TokenReply {
    id_token: String,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    exp: i64,
    nonce: Option<String>,
    sub: String,
}

impl Google {
    pub fn new(client_id: String, client_secret: String) -> Self {
        Self {
            client_id,
            client_secret,
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
        }
    }

    /// Where to send the seller. We ask only who they are, not for their name or email address.
    pub fn sign_in_url(&self, callback: &str, state: &str, sign_in: &SignIn) -> String {
        let mut url = Url::parse(&self.authorize_url).expect("the address is fixed");
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", callback)
            .append_pair("response_type", "code")
            .append_pair("scope", "openid")
            .append_pair("prompt", "select_account")
            .append_pair("state", state)
            .append_pair("nonce", &sign_in.nonce)
            .append_pair("code_challenge", &challenge(&sign_in.verifier))
            .append_pair("code_challenge_method", "S256");
        url.into()
    }

    /// Trades Google's code for the seller's permanent Google id. `Err` is for the log.
    pub async fn who(
        &self,
        http: &reqwest::Client,
        callback: &str,
        code: &str,
        sign_in: &SignIn,
    ) -> Result<String, String> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", callback),
            ("client_id", &self.client_id),
            ("client_secret", &self.client_secret),
            ("code_verifier", &sign_in.verifier),
        ];
        let reply = http
            .post(&self.token_url)
            .form(&form)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| e.to_string())?;
        let reply: TokenReply = reply.json().await.map_err(|e| e.to_string())?;
        read(&reply.id_token, &self.client_id, &sign_in.nonce)
    }
}

fn read(id_token: &str, client_id: &str, nonce: &str) -> Result<String, String> {
    let payload = id_token.split('.').nth(1).ok_or("the ID token has no payload")?;
    let payload = BASE64_URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|e| e.to_string())?;
    let claims: Claims = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
    let right = ["https://accounts.google.com", "accounts.google.com"].contains(&claims.iss.as_str())
        && claims.aud == client_id
        && claims.exp > Utc::now().timestamp()
        && claims.nonce.as_deref() == Some(nonce)
        && !claims.sub.is_empty();
    if right {
        Ok(claims.sub)
    } else {
        Err("the ID token is not for this sign-in".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_token_for_this_sign_in_counts() {
        let good = json!({ "iss": "https://accounts.google.com", "aud": "us", "exp": Utc::now().timestamp() + 60,
                           "nonce": "n", "sub": "123" });
        let check = |claims: &serde_json::Value| {
            let token = format!("h.{}.s", BASE64_URL_SAFE_NO_PAD.encode(claims.to_string()));
            read(&token, "us", "n")
        };
        assert_eq!(check(&good).as_deref(), Ok("123"));
        for (claim, value) in [
            ("iss", json!("https://evil.test")),
            ("aud", json!("them")),
            ("exp", json!(1)),
            ("nonce", json!("old")),
            ("nonce", json!(null)),
            ("sub", json!("")),
        ] {
            let mut bad = good.clone();
            bad[claim] = value;
            assert!(check(&bad).is_err(), "{claim}");
        }
        assert!(read("junk", "us", "n").is_err());
    }
}
