use std::{env, net::IpAddr, path::PathBuf};

use axum::http::HeaderValue;
use url::Url;

use crate::accounts::google::Google;

#[derive(Clone, Debug)]
pub struct Config {
    /// Where this service is reached, with no trailing slash. Photo links start with it.
    pub public_url: String,
    pub photos_dir: PathBuf,
    /// Websites whose pages may call the API from a browser, such as a React front end.
    pub allowed_origins: Vec<HeaderValue>,
    /// API requests allowed per IP address per minute.
    pub rate_limit_per_minute: u32,
    /// Proxies whose `X-Forwarded-For` we believe. Empty means nobody's.
    pub trusted_proxies: Vec<IpAddr>,
    /// Opens the seller tools to whoever sends this, as one test seller. For trying them out on
    /// your own computer, without Google.
    pub test_seller_token: Option<String>,
    /// Lets sellers sign in, and opens the seller tools to the AI apps they approve.
    pub google: Option<Google>,
    /// Hosts of the AI apps that sellers may connect.
    pub ai_apps: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            public_url: "http://localhost:3000".into(),
            photos_dir: "sample/photos".into(),
            allowed_origins: Vec::new(),
            rate_limit_per_minute: 120,
            trusted_proxies: Vec::new(),
            test_seller_token: None,
            google: None,
            ai_apps: vec!["claude.ai".into(), "chatgpt.com".into()],
        }
    }
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let mut config = Self::default();
        if let Ok(url) = env::var("PUBLIC_URL") {
            config.public_url = url.trim_end_matches('/').to_owned();
        }
        if let Ok(dir) = env::var("PHOTOS_DIR") {
            config.photos_dir = dir.into();
        }
        if let Ok(list) = env::var("ALLOWED_ORIGINS") {
            config.allowed_origins = origins(&list)?;
        }
        if let Ok(limit) = env::var("RATE_LIMIT_PER_MINUTE") {
            config.rate_limit_per_minute = limit
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or("RATE_LIMIT_PER_MINUTE must be a whole number above 0")?;
        }
        if let Ok(list) = env::var("TRUSTED_PROXIES") {
            config.trusted_proxies = list
                .split(',')
                .map(str::trim)
                .filter(|ip| !ip.is_empty())
                .map(|ip| {
                    ip.parse()
                        .map_err(|_| format!("TRUSTED_PROXIES: {ip} is not an IP address"))
                })
                .collect::<Result<_, _>>()?;
        }
        if let Ok(token) = env::var("TEST_SELLER_TOKEN") {
            config.test_seller_token = Some(test_token(token, &config.public_url)?);
        }
        if let Ok(list) = env::var("AI_APPS") {
            config.ai_apps = list
                .split(',')
                .map(|host| host.trim().to_lowercase())
                .filter(|host| !host.is_empty())
                .collect();
        }
        let setting = |name| env::var(name).ok().filter(|value: &String| !value.is_empty());
        config.google = match (setting("GOOGLE_CLIENT_ID"), setting("GOOGLE_CLIENT_SECRET")) {
            (Some(id), Some(secret)) => Some(Google::new(id, secret)),
            (None, None) => None,
            _ => return Err("Set both GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET, or neither".into()),
        };
        if config.google.is_some()
            && !config.public_url.starts_with("https://")
            && !is_local(&config.public_url)
        {
            return Err("Sellers can sign in only over https, so PUBLIC_URL must start with https://".into());
        }
        Ok(config)
    }
}

fn is_local(public_url: &str) -> bool {
    let url = Url::parse(public_url).ok();
    let host = url.as_ref().and_then(Url::host_str);
    matches!(host, Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// A shared token is no way to protect real stores, so a public service refuses to start with one.
fn test_token(token: String, public_url: &str) -> Result<String, String> {
    if !is_local(public_url) {
        return Err("TEST_SELLER_TOKEN is only for a PUBLIC_URL on localhost".into());
    }
    if token.len() < 16 {
        return Err("TEST_SELLER_TOKEN must have at least 16 characters".into());
    }
    Ok(token)
}

/// Browsers send an origin as scheme, host and port only, so anything else would never match.
fn origins(list: &str) -> Result<Vec<HeaderValue>, String> {
    list.split(',')
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
        .map(|origin| {
            Url::parse(origin)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .filter(|url| url.origin().ascii_serialization() == origin)
                .and_then(|_| origin.parse().ok())
                .ok_or_else(|| format!("ALLOWED_ORIGINS: {origin} must look like https://example.com"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_token_never_opens_a_public_service() {
        let token = || "a-long-test-token".to_owned();
        assert!(test_token(token(), "http://localhost:3000").is_ok());
        assert!(test_token(token(), "https://good-turn.test").is_err());
        assert!(test_token(token(), "http://localhost.evil.test").is_err());
        assert!(test_token("short".into(), "http://localhost:3000").is_err());
    }

    #[test]
    fn origins_are_exact() {
        assert_eq!(
            origins("http://localhost:5173, https://shop.test").unwrap().len(),
            2
        );
        assert!(origins("").unwrap().is_empty());
        for bad in [
            "*",
            "null",
            "shop.test",
            "https://shop.test/",
            "https://shop.test/app",
            "ftp://shop.test",
        ] {
            assert!(origins(bad).is_err(), "{bad}");
        }
    }
}
