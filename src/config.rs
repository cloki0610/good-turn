use std::{env, net::IpAddr, path::PathBuf};

use axum::http::HeaderValue;
use url::Url;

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
}

impl Default for Config {
    fn default() -> Self {
        Self {
            public_url: "http://localhost:3000".into(),
            photos_dir: "sample/photos".into(),
            allowed_origins: Vec::new(),
            rate_limit_per_minute: 120,
            trusted_proxies: Vec::new(),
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
        Ok(config)
    }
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
