//! SSRF guard for `fetch_content`: an address that points into the host's own network (loopback, private, link-local,
//! cloud metadata, CGNAT, ...) is refused unless an `ssrf.allowRanges` CIDR covers it. The rules are pi-web-access's
//! (`ssrf-protection.ts`), with one deliberate difference: an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) is judged
//! by its IPv4 address for the allow ranges too.
//!
//! The guard runs at three points: the resolver drops blocked addresses of every hostname (so it sees the address
//! the connection uses), the first URL and every redirect hop are checked when they are IP literals (reqwest does not
//! resolve those), and redirects must stay http or https and under [`MAX_REDIRECTS`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::{Action, Attempt, Policy};

use crate::Cidr;

/// Redirects followed at most (pi-web-access's limit).
pub(crate) const MAX_REDIRECTS: usize = 5;

/// Why `ip` must not be fetched, or `None` when it may be. An allow range covering the address wins.
pub(crate) fn block_reason(ip: IpAddr, allow: &[Cidr]) -> Option<&'static str> {
    let judged = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    };
    if allow.iter().any(|c| c.contains(ip) || c.contains(judged)) {
        return None;
    }
    match judged {
        IpAddr::V4(v4) => v4_reason(v4),
        IpAddr::V6(v6) => v6_reason(v6),
    }
}

fn v4_reason(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, _, _] = ip.octets();
    Some(match (a, b) {
        _ if ip == Ipv4Addr::new(169, 254, 169, 254) => "the cloud metadata address",
        (0, _) => "unspecified",
        (10, _) | (172, 16..=31) | (192, 168) => "private",
        (127, _) => "loopback",
        (100, 64..=127) => "carrier-grade NAT",
        (169, 254) => "link-local",
        (198, 18 | 19) => "benchmarking range (often a fake-IP proxy)",
        (224.., _) => "multicast or reserved",
        _ => return None,
    })
}

fn v6_reason(ip: Ipv6Addr) -> Option<&'static str> {
    let first = ip.segments()[0];
    if ip.is_unspecified() {
        Some("unspecified")
    } else if ip.is_loopback() {
        Some("loopback")
    } else if first & 0xfe00 == 0xfc00 {
        Some("unique local")
    } else if first & 0xffc0 == 0xfe80 {
        Some("link-local")
    } else {
        None
    }
}

fn blocked_message(ip: IpAddr, reason: &str) -> String {
    format!("address blocked: {ip} is {reason}")
}

/// Checks a URL whose host is an IP literal. Hostnames are left to the resolver.
pub(crate) fn check_literal(url: &Url, allow: &[Cidr]) -> Result<(), String> {
    let literal = url
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|h| h.parse::<IpAddr>().ok());
    match literal.and_then(|ip| block_reason(ip, allow).map(|r| (ip, r))) {
        Some((ip, reason)) => Err(blocked_message(ip, reason)),
        None => Ok(()),
    }
}

/// The verdict on one redirect hop: `previous` is how many requests came before it.
fn hop_verdict(url: &Url, previous: usize, allow: &[Cidr]) -> Result<(), String> {
    if previous > MAX_REDIRECTS {
        return Err(format!("too many redirects (more than {MAX_REDIRECTS})"));
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "redirect to a {} URL refused; only http and https",
            url.scheme()
        ));
    }
    check_literal(url, allow)
}

fn redirect_hop(attempt: Attempt<'_>, allow: &[Cidr]) -> Action {
    match hop_verdict(attempt.url(), attempt.previous().len(), allow) {
        Ok(()) => attempt.follow(),
        Err(reason) => attempt.error(reason),
    }
}

/// The addresses of `host` the guard allows. When none remain, the error names the first refused address.
fn allowed_addrs(host: &str, found: Vec<SocketAddr>, allow: &[Cidr]) -> Result<Vec<SocketAddr>, String> {
    let verdicts: Vec<(SocketAddr, Option<&'static str>)> =
        found.into_iter().map(|a| (a, block_reason(a.ip(), allow))).collect();
    let refused = verdicts
        .iter()
        .find_map(|(a, reason)| reason.map(|r| blocked_message(a.ip(), r)));
    let kept: Vec<SocketAddr> = verdicts
        .into_iter()
        .filter_map(|(a, reason)| reason.is_none().then_some(a))
        .collect();
    if kept.is_empty() {
        let why = refused.unwrap_or_else(|| "no addresses".to_owned());
        return Err(format!("{host}: {why}"));
    }
    Ok(kept)
}

/// Resolves hostnames with the system resolver and keeps only the addresses the guard allows.
struct GuardedResolver {
    allow: Vec<Cidr>,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allow = self.allow.clone();
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let found: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let addrs: Addrs = Box::new(allowed_addrs(&host, found, &allow)?.into_iter());
            Ok(addrs)
        })
    }
}

/// A reqwest client with the guard, built with `configure` (the user agent). It connects directly (`no_proxy`: an env
/// proxy would connect to the target itself, so the resolver would never see it), resolves through [`GuardedResolver`]
/// and checks every redirect hop.
pub(crate) fn guarded_client(
    allow: &[Cidr],
    configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> Result<reqwest::Client, reqwest::Error> {
    spidair_http::build_client(|builder| {
        let redirect_allow = allow.to_vec();
        configure(
            builder
                .no_proxy()
                .dns_resolver(GuardedResolver { allow: allow.to_vec() })
                .redirect(Policy::custom(move |attempt| redirect_hop(attempt, &redirect_allow))),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn ranges(list: &[&str]) -> Vec<Cidr> {
        list.iter().map(|s| Cidr::from_str(s).unwrap()).collect()
    }

    fn blocked(ip: &str, allow: &[&str]) -> bool {
        block_reason(ip.parse().unwrap(), &ranges(allow)).is_some()
    }

    #[test]
    fn private_and_special_v4_addresses_are_blocked_by_default() {
        for ip in [
            "127.0.0.1",
            "127.255.0.9",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "10.0.0.178",
            "100.64.0.1",
            "169.254.169.254",
            "169.254.1.1",
            "0.0.0.0",
            "0.1.2.3",
            "198.18.0.7",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(blocked(ip, &[]), "{ip} must be blocked");
        }
        for ip in [
            "172.32.0.1",
            "172.15.0.1",
            "100.128.0.1",
            "100.63.0.1",
            "8.8.8.8",
            "1.1.1.1",
        ] {
            assert!(!blocked(ip, &[]), "{ip} must be allowed");
        }
    }

    #[test]
    fn v6_addresses_follow_the_node_rules() {
        for ip in ["::1", "::", "fe80::1", "febf::1", "fc00::1", "fd12::1", "fdff::1"] {
            assert!(blocked(ip, &[]), "{ip} must be blocked");
        }
        for ip in ["2001:db8::1", "2606:4700:4700::1111", "fec0::1", "fe00::1"] {
            assert!(!blocked(ip, &[]), "{ip} must be allowed");
        }
    }

    #[test]
    fn mapped_v6_is_judged_by_the_embedded_v4() {
        for ip in [
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:0.0.0.0",
        ] {
            assert!(blocked(ip, &[]), "{ip} must be blocked");
        }
        assert!(!blocked("::ffff:8.8.8.8", &[]));
        assert!(
            !blocked("::ffff:127.0.0.1", &["127.0.0.1/32"]),
            "a v4 range covers its mapped form"
        );
    }

    #[tokio::test]
    async fn resolver_keeps_only_allowed_addresses() {
        let name = || Name::from_str("localhost").unwrap();
        let resolve = |allow: &[&str]| GuardedResolver { allow: ranges(allow) }.resolve(name());
        let Err(err) = resolve(&[]).await else {
            panic!("localhost must be refused by default")
        };
        assert!(err.to_string().starts_with("localhost: address blocked"), "{err}");
        let addrs: Vec<SocketAddr> = resolve(&["127.0.0.1/32"]).await.unwrap().collect();
        assert!(
            !addrs.is_empty() && addrs.iter().all(|a| a.ip() == "127.0.0.1".parse::<IpAddr>().unwrap()),
            "{addrs:?}"
        );
        let unknown = GuardedResolver { allow: Vec::new() }.resolve(Name::from_str("no-such-host.invalid").unwrap());
        assert!(unknown.await.is_err());
    }

    #[test]
    fn allow_ranges_lift_the_block_by_masked_network() {
        assert!(!blocked("10.0.0.178", &["10.0.0.178/32"]));
        assert!(blocked("10.0.0.179", &["10.0.0.178/32"]));
        assert!(
            !blocked("10.200.1.1", &["10.1.2.3/8"]),
            "host bits in the range do not matter"
        );
        assert!(!blocked("127.0.0.1", &["127.0.0.1/32"]));
        assert!(blocked("127.0.0.2", &["127.0.0.1/32"]));
        assert!(!blocked("fd00::5", &["fd00::/8"]));
        assert!(blocked("fc00::1", &["fd00::/8"]), "fd00::/8 covers the fd byte only");
        assert!(blocked("fd00::5", &["fe80::/10"]));
        assert!(blocked("::1", &["127.0.0.0/8"]), "a v4 range never covers v6");
    }

    #[test]
    fn literal_urls_are_checked_before_any_connection() {
        let url = |s: &str| Url::parse(s).unwrap();
        assert!(
            check_literal(&url("http://127.0.0.1:8080/x"), &[])
                .unwrap_err()
                .contains("loopback")
        );
        assert!(
            check_literal(&url("http://[::1]/"), &[])
                .unwrap_err()
                .starts_with("address blocked: ::1")
        );
        assert!(
            check_literal(&url("http://0x7f.1/"), &[]).is_err(),
            "normalised to 127.0.0.1"
        );
        assert!(check_literal(&url("http://[::1]/"), &ranges(&["::1/128"])).is_ok());
        assert!(check_literal(&url("https://example.com/"), &[]).is_ok());
    }

    #[test]
    fn redirect_hops_are_checked() {
        let url = |s: &str| Url::parse(s).unwrap();
        let ok = |u: &str, n: usize| hop_verdict(&url(u), n, &[]).is_ok();
        assert!(ok("https://example.com/next", 1));
        assert!(ok("https://example.com/next", MAX_REDIRECTS));
        assert!(!ok("https://example.com/next", MAX_REDIRECTS + 1), "hop limit");
        assert!(!ok("file:///etc/passwd", 1));
        assert!(
            hop_verdict(&url("http://10.0.0.1/"), 1, &[])
                .unwrap_err()
                .starts_with("address blocked: 10.0.0.1")
        );
        assert!(hop_verdict(&url("http://169.254.169.254/latest/meta-data/"), 1, &[]).is_err());
    }

    #[test]
    fn block_message_names_the_address_and_reason() {
        assert_eq!(
            blocked_message("10.0.0.1".parse().unwrap(), "private"),
            "address blocked: 10.0.0.1 is private"
        );
    }
}
