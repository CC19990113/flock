use std::net::IpAddr;
use std::sync::LazyLock;

use reqwest::{Client, Url, redirect};

pub(super) fn client() -> super::Result<&'static Client> {
    static CLIENT: LazyLock<Result<Client, reqwest::Error>> =
        LazyLock::new(|| Client::builder().redirect(redirect::Policy::none()).build());
    CLIENT.as_ref().map_err(|_| {
        super::FlockError::Internal("failed to initialize federation push client".into())
    })
}

// The callback may select a configured base, never supply the destination.
pub(super) fn callback_base<'a>(
    callback: &str,
    configured: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let candidate = Url::parse(callback.trim().trim_end_matches('/')).ok()?;
    if !matches!(candidate.scheme(), "http" | "https")
        || candidate.query().is_some()
        || candidate.fragment().is_some()
    {
        return None;
    }
    let host = candidate.host_str()?.trim_matches(['[', ']']);
    if let Ok(addr) = host.parse::<IpAddr>() {
        let link_local = match addr.to_canonical() {
            IpAddr::V4(ip) => ip.is_link_local(),
            IpAddr::V6(ip) => ip.is_unicast_link_local(),
        };
        if link_local {
            return None;
        }
    }

    configured
        .into_iter()
        .map(|base| base.trim().trim_end_matches('/'))
        .find(|base| {
            super::is_http_federation_url(base)
                && Url::parse(base).is_ok_and(|url| url == candidate)
        })
}

#[cfg(test)]
mod tests {
    use super::callback_base;

    #[test]
    fn callback_base_uses_only_the_registered_destination() {
        let configured = [
            "https://east.example.invalid/service",
            "https://west.example.invalid/",
        ];
        assert_eq!(
            callback_base("https://EAST.example.invalid:443/service/", configured),
            Some("https://east.example.invalid/service")
        );
        assert_eq!(
            callback_base("https://west.example.invalid", configured),
            Some("https://west.example.invalid")
        );
        for url in [
            "https://other.example.invalid/service",
            "http://east.example.invalid/service",
            "https://east.example.invalid:9000/service",
            "https://east.example.invalid/elsewhere",
        ] {
            assert_eq!(callback_base(url, configured), None);
        }
    }

    #[test]
    fn callback_base_rejects_unusable_destinations() {
        for url in [
            "https://east.example.invalid/?page=1",
            "https://east.example.invalid/#section",
            "http://169.254.1.2",
            "http://[fe80::1]",
            "http://[::ffff:169.254.1.2]",
        ] {
            assert_eq!(callback_base(url, [url]), None);
        }
    }
}
