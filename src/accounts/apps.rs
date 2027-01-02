//! Which AI app is asking. An app names itself with the address of a document
//! about it (an OAuth Client ID Metadata Document). We read such a document
//! only from hosts on our own list, so nobody can send us to an address of
//! theirs, and nobody can pass off a page of their own as a known app.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Deserialize;
use url::{Host, Url};

use crate::catalog::clean;

const DOCUMENT_MAX: usize = 16 * 1024;
const KEEP: Duration = Duration::from_secs(300);
const KEEP_MAX: usize = 500;

#[derive(Clone, Debug, Deserialize)]
pub struct App {
    pub client_id: String,
    #[serde(rename = "client_name")]
    pub name: String,
    redirect_uris: Vec<String>,
}

pub struct Apps {
    hosts: Vec<String>,
    /// Lets an app on this computer describe itself over plain HTTP.
    local: bool,
    known: Mutex<HashMap<String, (Instant, App)>>,
}

impl Apps {
    pub fn new(hosts: Vec<String>, local: bool) -> Self {
        Self {
            hosts,
            local,
            known: Mutex::default(),
        }
    }

    /// `None` means we don't know the app, or its document is wrong.
    pub async fn find(&self, http: &reqwest::Client, client_id: &str) -> Option<App> {
        let url = self.trusted(client_id)?;
        if let Some((read, app)) = self.known().get(client_id)
            && read.elapsed() < KEEP
        {
            return Some(app.clone());
        }
        let document = match fetch(http, url).await {
            Ok(document) => document,
            Err(cause) => {
                tracing::warn!(%cause, client_id, "could not read an app's document");
                return None;
            }
        };
        let mut app: App = serde_json::from_slice(&document).ok()?;
        if app.client_id != client_id {
            return None;
        }
        app.name = clean(&app.name).replace('\n', " ").chars().take(60).collect();
        let mut known = self.known();
        if known.len() >= KEEP_MAX {
            known.clear();
        }
        known.insert(client_id.to_owned(), (Instant::now(), app.clone()));
        Some(app)
    }

    fn known(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, App)>> {
        self.known.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn trusted(&self, client_id: &str) -> Option<Url> {
        let url = Url::parse(client_id).ok()?;
        let host = url.host_str()?;
        let https = url.scheme() == "https" && url.port().is_none();
        let fits = (https || (self.local && is_loopback(&url)))
            && self.hosts.iter().any(|h| h == host)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.as_str() == client_id
            && client_id.len() <= 300;
        fits.then_some(url)
    }
}

impl App {
    /// Whether the app may be answered at this address. It must be one the app lists, and on the
    /// app's own host or on the seller's own computer.
    pub fn allows(&self, redirect_uri: &str) -> bool {
        let (Ok(asked), Ok(own)) = (Url::parse(redirect_uri), Url::parse(&self.client_id)) else {
            return false;
        };
        if is_loopback(&asked) {
            // A program on the seller's computer gets a new port each time (RFC 8252, section 7.3).
            let no_port = |mut url: Url| url.set_port(None).is_ok().then_some(url);
            let asked = no_port(asked);
            let mut listed = self.redirect_uris.iter().filter_map(|u| Url::parse(u).ok());
            return asked.is_some() && listed.any(|u| is_loopback(&u) && no_port(u) == asked);
        }
        asked.scheme() == "https"
            && asked.host() == own.host()
            && self.redirect_uris.iter().any(|u| u == redirect_uri)
    }
}

pub fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http"
        && url.username().is_empty()
        && match url.host() {
            Some(Host::Domain(name)) => name == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}

async fn fetch(http: &reqwest::Client, url: Url) -> Result<Vec<u8>, String> {
    let mut reply = http.get(url).send().await.map_err(|e| e.to_string())?;
    if reply.status() != reqwest::StatusCode::OK {
        return Err(format!("status {}", reply.status()));
    }
    let mut document = Vec::new();
    while let Some(part) = reply.chunk().await.map_err(|e| e.to_string())? {
        document.extend_from_slice(&part);
        if document.len() > DOCUMENT_MAX {
            return Err("the document is too long".into());
        }
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_come_only_from_listed_hosts() {
        let apps = Apps::new(vec!["claude.ai".into()], false);
        assert!(
            apps.trusted("https://claude.ai/oauth/claude-code-client-metadata")
                .is_some()
        );
        for bad in [
            "https://evil.test/claude.ai",
            "https://claude.ai.evil.test/x",
            "https://claude.ai@evil.test/x",
            "https://claude.ai:8443/x",
            "http://claude.ai/x",
            "https://claude.ai/x?next=https://evil.test",
            "https://claude.ai/x#y/../z?",
            "http://localhost/x",
            "http://169.254.169.254/latest",
            "claude",
        ] {
            assert!(apps.trusted(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn answers_go_only_to_the_apps_own_addresses() {
        let app = App {
            client_id: "https://claude.ai/oauth/x".into(),
            name: "Claude".into(),
            redirect_uris: vec![
                "https://claude.ai/api/mcp/auth_callback".into(),
                "http://localhost/callback".into(),
                "https://elsewhere.test/callback".into(),
            ],
        };
        for good in [
            "https://claude.ai/api/mcp/auth_callback",
            "http://localhost:3118/callback",
            "http://localhost/callback",
        ] {
            assert!(app.allows(good), "{good}");
        }
        for bad in [
            "https://claude.ai/api/mcp/auth_callback/",
            "https://claude.ai/other",
            "https://elsewhere.test/callback",
            "http://localhost:3118/other",
            "http://localhost:3118/callback?x=1",
            "http://127.0.0.1:3118/callback",
            "https://localhost/callback",
            "http://localhost.evil.test/callback",
            "http://localhost@evil.test/callback",
            "",
        ] {
            assert!(!app.allows(bad), "{bad}");
        }
    }
}
