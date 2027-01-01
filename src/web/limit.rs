//! Limits how many requests one address can make. Counts live in memory, so
//! they apply to one running copy of the service.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::api;

const WINDOW: Duration = Duration::from_secs(60);
/// Old entries are dropped once the table reaches this size.
const TABLE_MAX: usize = 50_000;

pub struct Limiter {
    per_window: u32,
    trusted_proxies: Vec<IpAddr>,
    seen: Mutex<HashMap<IpAddr, (Instant, u32)>>,
}

impl Limiter {
    pub fn new(per_window: u32, trusted_proxies: Vec<IpAddr>) -> Self {
        Self {
            per_window,
            trusted_proxies,
            seen: Mutex::default(),
        }
    }

    /// Counts a request. `Err` holds how long until the address may try again.
    fn check(&self, address: IpAddr, now: Instant) -> Result<(), Duration> {
        let mut seen = self.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen.len() >= TABLE_MAX && !seen.contains_key(&address) {
            seen.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
            if seen.len() >= TABLE_MAX {
                // Too many addresses at once to keep count of. Forget them rather than run out of memory.
                seen.clear();
            }
        }
        let (start, count) = seen.entry(address).or_insert((now, 0));
        if now.duration_since(*start) >= WINDOW {
            (*start, *count) = (now, 0);
        }
        if *count >= self.per_window {
            return Err(WINDOW - now.duration_since(*start));
        }
        *count += 1;
        Ok(())
    }

    /// The address to count. Anyone can write an `X-Forwarded-For` header, so
    /// it is read only from our own proxies, and only the part they added.
    fn client(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let mut client = peer.to_canonical();
        let hops: Vec<&str> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .collect();
        for hop in hops.iter().rev() {
            if !self.trusted_proxies.contains(&client) {
                break;
            }
            match hop.trim().parse::<IpAddr>() {
                Ok(address) => client = address.to_canonical(),
                Err(_) => break,
            }
        }
        match client {
            // One IPv6 customer usually holds a whole /64.
            IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & (!0 << 64))),
            v4 => v4,
        }
    }
}

pub async fn enforce(State(limiter): State<Arc<Limiter>>, request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED), |info| info.0.ip());
    let client = limiter.client(peer, request.headers());
    match limiter.check(client, Instant::now()) {
        Ok(()) => next.run(request).await,
        Err(wait) => {
            let seconds = wait.as_secs() + 1;
            let message = format!("Too many requests. Try again in {seconds} seconds.");
            let retry = [(header::RETRY_AFTER, seconds.to_string())];
            (
                retry,
                api::error(StatusCode::TOO_MANY_REQUESTS, "too_many_requests", &message),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn forwarded(value: &str) -> HeaderMap {
        HeaderMap::from_iter([("x-forwarded-for".parse().unwrap(), value.parse().unwrap())])
    }

    #[test]
    fn the_limit_is_per_address_and_resets() {
        let limiter = Limiter::new(2, vec![]);
        let start = Instant::now();
        let (a, b) = (ip("192.0.2.1"), ip("192.0.2.2"));
        assert!(limiter.check(a, start).is_ok());
        assert!(limiter.check(a, start).is_ok());
        assert_eq!(limiter.check(a, start), Err(WINDOW));
        assert!(limiter.check(b, start).is_ok());
        assert!(limiter.check(a, start + WINDOW).is_ok());
    }

    #[test]
    fn a_forwarded_address_counts_only_from_our_proxy() {
        let limiter = Limiter::new(1, vec![ip("10.0.0.1")]);
        let headers = forwarded("1.1.1.1, 203.0.113.9");
        assert_eq!(limiter.client(ip("198.51.100.7"), &headers), ip("198.51.100.7"));
        // 1.1.1.1 was written by the client, so it is ignored.
        assert_eq!(limiter.client(ip("10.0.0.1"), &headers), ip("203.0.113.9"));
        assert_eq!(limiter.client(ip("10.0.0.1"), &forwarded("junk")), ip("10.0.0.1"));
    }

    #[test]
    fn one_ipv6_network_is_one_address() {
        let limiter = Limiter::new(1, vec![]);
        let none = HeaderMap::new();
        assert_eq!(
            limiter.client(ip("2001:db8::1"), &none),
            limiter.client(ip("2001:db8::ffff:2"), &none)
        );
        assert_ne!(
            limiter.client(ip("2001:db8::1"), &none),
            limiter.client(ip("2001:db8:0:1::1"), &none)
        );
    }
}
