use url::Url;

/// Checks that a link leads to a payment page on an approved provider's own
/// address, and returns it in one standard form. `Err` says what to do instead.
pub fn check(link: &str) -> Result<String, &'static str> {
    const USE: &str = "Use a payment link made with Stripe (https://buy.stripe.com/...), \
        Wise Business (https://wise.com/pay/r/...) or Monzo Business (https://monzo.com/pay/r/...).";

    let mut url = Url::parse(link.trim()).map_err(|_| USE)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(USE);
    }
    // Options in the address could change what the buyer sees, so only the link itself is kept.
    url.set_query(None);
    url.set_fragment(None);

    let code = match url.host_str() {
        Some("buy.stripe.com") => url.path().strip_prefix('/'),
        Some("wise.com" | "monzo.com") => url.path().strip_prefix("/pay/r/"),
        _ => None,
    }
    .ok_or(USE)?;
    if code.starts_with("test_") {
        return Err("This is a Stripe test link, which takes no money. Make the link in live mode.");
    }
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if code.is_empty() || code.len() > 200 || !code.bytes().all(plain) {
        return Err(USE);
    }
    Ok(url.into())
}

/// Who runs the page behind a link that has passed [`check`].
pub fn provider(link: &str) -> &'static str {
    if link.starts_with("https://wise.com/") {
        "Wise"
    } else if link.starts_with("https://monzo.com/") {
        "Monzo"
    } else {
        "Stripe"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_approved_payment_pages_pass() {
        for good in [
            "https://buy.stripe.com/cN25nr0iZ7bUa7meUY",
            "https://wise.com/pay/r/Ab3-x_9",
            "https://monzo.com/pay/r/shop_Ab3",
        ] {
            assert_eq!(check(good).as_deref(), Ok(good));
        }
        assert_eq!(
            check(" https://BUY.stripe.com/abc?prefilled_email=a@b.test#x ").as_deref(),
            Ok("https://buy.stripe.com/abc")
        );
        for bad in [
            "",
            "buy.stripe.com/abc",
            "http://buy.stripe.com/abc",
            "https://buy.stripe.com/",
            "https://buy.stripe.com/test_abc",
            "https://buy.stripe.com/a/b",
            "https://buy.stripe.com/a%2Fb",
            "https://buy.stripe.com:8443/abc",
            "https://buy.stripe.com.evil.test/abc",
            "https://buy.stripe.com@evil.test/abc",
            "https://evil.test/buy.stripe.com/abc",
            "https://donate.stripe.com/abc",
            "https://wise.com/pay/me/someone",
            "https://wise.com/pay/r/../me/someone",
            "https://monzo.me/someone/20",
            "javascript:alert(1)",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }
}
