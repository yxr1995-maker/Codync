//! Dual-layer SSRF policy, URL scheme allowlist, DNS rebinding protection, and URL sanitization.

use super::BrowserError;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::time::Duration;
use url::{Host, Url};

const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_URL_BYTES: usize = 16 * 1024;

/// Blocked cloud metadata hostnames (lowercased, trailing dot stripped).
const METADATA_HOSTS: &[&str] = &[
    "metadata.google.internal",
    "metadata.goog",
    "metadata.azure.internal",
    "instance-data",
    "instance-data.ec2.internal",
];

/// Dynamic port allowlist/blocklist evaluated per navigation or CDP request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyContext {
    /// Host API port on loopback — unconditionally blocked.
    pub host_api_port: u16,
    /// Active CDP WebSocket ports on loopback — unconditionally blocked.
    pub cdp_ports: Vec<u16>,
    /// Active `devServers` loopback ports registered for this bot — explicitly allowed on loopback.
    pub allowed_dev_server_ports: Vec<u16>,
}

/// Async DNS resolver abstraction so production uses `tokio::net::lookup_host` and tests can simulate rebinding.
pub trait DnsResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, BrowserError>> + Send + 'a>>;
}

/// Default OS resolver backed by `tokio::net::lookup_host` with a bounded timeout.
#[derive(Debug, Default)]
pub struct SystemDnsResolver;

impl DnsResolver for SystemDnsResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, BrowserError>> + Send + 'a>> {
        Box::pin(async move {
            let lookup = tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_| BrowserError::BadRequest(format!("DNS lookup timed out for `{host}`")))?
                .map_err(|e| BrowserError::BadRequest(format!("DNS lookup failed for `{host}`: {e}")))?;
            let ips: Vec<IpAddr> = lookup.map(|addr| addr.ip()).collect();
            if ips.is_empty() {
                return Err(BrowserError::BadRequest(format!("DNS lookup returned no addresses for `{host}`")));
            }
            Ok(ips)
        })
    }
}

/// Validates `raw` against the scheme allowlist, metadata blocklists, private/loopback rules, and DNS resolution.
///
/// `is_top_level` must be `true` at RPC entry points (`browserOpen`, `browserNavigate`) and for CDP `Document`/`SubDocument`
/// requests. Top-level `data:` URLs are hard-rejected; subresource `data:` URLs are checked against dangerous MIME types.
pub async fn validate_url(
    raw: &str,
    ctx: &PolicyContext,
    is_top_level: bool,
    resolver: &dyn DnsResolver,
) -> Result<(), BrowserError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BrowserError::BadRequest("URL must not be empty".into()));
    }
    if raw.len() > MAX_URL_BYTES {
        return Err(BrowserError::BadRequest("URL exceeds maximum length".into()));
    }
    if raw.chars().any(char::is_control) {
        return Err(BrowserError::BadRequest("URL contains control characters".into()));
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }

    let parsed = Url::parse(trimmed).map_err(|e| BrowserError::BadRequest(format!("invalid URL: {e}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        "data" if !is_top_level => return validate_subresource_data_url(trimmed),
        scheme => {
            return Err(BrowserError::Forbidden(format!("URL scheme `{scheme}:` is not allowed")));
        }
    }

    let Some(host) = parsed.host() else {
        return Err(BrowserError::BadRequest("URL has no host".into()));
    };
    let port = parsed.port_or_known_default().ok_or_else(|| BrowserError::BadRequest("URL has no port".into()))?;

    match host {
        Host::Ipv4(ip) => check_ip_and_port(IpAddr::V4(ip), port, ctx),
        Host::Ipv6(ip) => check_ip_and_port(IpAddr::V6(ip), port, ctx),
        Host::Domain(domain) => {
            let normalized = domain.trim_end_matches('.').to_ascii_lowercase();
            if normalized.is_empty() {
                return Err(BrowserError::BadRequest("URL has an empty host".into()));
            }
            if is_metadata_hostname(&normalized) {
                return Err(BrowserError::Forbidden(format!("access to metadata host `{normalized}` is blocked")));
            }
            if normalized == "localhost" || normalized.ends_with(".localhost") {
                check_ip_and_port(IpAddr::V4(Ipv4Addr::LOCALHOST), port, ctx)?;
                check_ip_and_port(IpAddr::V6(Ipv6Addr::LOCALHOST), port, ctx)?;
                return Ok(());
            }
            let ips = resolver.resolve(&normalized, port).await?;
            if ips.is_empty() {
                return Err(BrowserError::BadRequest(format!("DNS lookup returned no addresses for `{normalized}`")));
            }
            for ip in ips {
                check_ip_and_port(ip, port, ctx)?;
            }
            Ok(())
        }
    }
}

fn validate_subresource_data_url(raw: &str) -> Result<(), BrowserError> {
    let trimmed = raw.trim();
    if !trimmed.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:")) {
        return Err(BrowserError::Forbidden("URL scheme is not allowed".into()));
    }
    let rest = trimmed.get(5..).unwrap_or_default();
    let Some((meta, _)) = rest.split_once(',') else {
        return Err(BrowserError::Forbidden("malformed `data:` URL".into()));
    };
    let media_type: String = meta
        .split(';')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if matches!(
        media_type.as_str(),
        "text/html"
            | "image/svg+xml"
            | "application/xhtml+xml"
            | "text/xml"
            | "application/xml"
            | "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
    ) {
        return Err(BrowserError::Forbidden(format!("active `data:` media type `{media_type}` is blocked")));
    }
    Ok(())
}

/// Parses a CDP `Network.responseReceived` `remoteIPAddress` (stripping optional `[...]` and `%zone`).
pub fn parse_remote_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let no_brackets = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(trimmed);
    let no_zone = no_brackets.split('%').next().unwrap_or(no_brackets);
    let clean = no_zone.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(no_zone);
    clean.parse::<IpAddr>().ok()
}

fn is_metadata_hostname(host: &str) -> bool {
    METADATA_HOSTS.contains(&host) || host.ends_with(".metadata.google.internal")
}

/// Validates a single resolved or literal IP address and destination port against SSRF rules.
pub fn check_ip_and_port(ip: IpAddr, port: u16, ctx: &PolicyContext) -> Result<(), BrowserError> {
    let canonical = ip.to_canonical();
    match canonical {
        IpAddr::V4(v4) => check_ipv4_and_port(v4, port, ctx),
        IpAddr::V6(v6) => check_ipv6_and_port(v6, port, ctx),
    }
}

fn check_ipv4_and_port(v4: Ipv4Addr, port: u16, ctx: &PolicyContext) -> Result<(), BrowserError> {
    if is_metadata_ipv4(v4) {
        return Err(BrowserError::Forbidden(format!("access to cloud metadata IP {v4} is blocked")));
    }
    if v4.is_loopback() {
        return check_loopback_port(port, ctx);
    }
    if is_disallowed_non_loopback_ipv4(v4) {
        return Err(BrowserError::Forbidden(format!("access to private or reserved IP {v4} is blocked")));
    }
    Ok(())
}

fn check_ipv6_and_port(v6: Ipv6Addr, port: u16, ctx: &PolicyContext) -> Result<(), BrowserError> {
    if is_metadata_ipv6(v6) {
        return Err(BrowserError::Forbidden(format!("access to cloud metadata IP {v6} is blocked")));
    }
    if let Some(embedded_v4) = embedded_ipv4(v6) {
        return check_ipv4_and_port(embedded_v4, port, ctx);
    }
    if v6.is_loopback() {
        return check_loopback_port(port, ctx);
    }
    if is_disallowed_non_loopback_ipv6(v6) {
        return Err(BrowserError::Forbidden(format!("access to private or reserved IP {v6} is blocked")));
    }
    Ok(())
}

fn check_loopback_port(port: u16, ctx: &PolicyContext) -> Result<(), BrowserError> {
    if ctx.host_api_port != 0 && port == ctx.host_api_port {
        return Err(BrowserError::Forbidden(format!("access to host API port {port} is blocked")));
    }
    if ctx.cdp_ports.contains(&port) {
        return Err(BrowserError::Forbidden(format!("access to CDP debug port {port} is blocked")));
    }
    if ctx.allowed_dev_server_ports.contains(&port) {
        return Ok(());
    }
    Err(BrowserError::Forbidden(format!(
        "access to loopback port {port} is blocked (not an active devServer for this bot)"
    )))
}

fn is_metadata_ipv4(v4: Ipv4Addr) -> bool {
    matches!(v4.octets(), [169, 254, 169, 254 | 253 | 123] | [169, 254, 170, 2] | [100, 100, 100, 200])
}

fn is_metadata_ipv6(v6: Ipv6Addr) -> bool {
    v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
}

fn embedded_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let s = v6.segments();
    // NAT64 well-known prefix 64:ff9b::/96.
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        return Some(Ipv4Addr::new(
            u8::try_from(s[6] >> 8).unwrap_or(0),
            u8::try_from(s[6] & 0xff).unwrap_or(0),
            u8::try_from(s[7] >> 8).unwrap_or(0),
            u8::try_from(s[7] & 0xff).unwrap_or(0),
        ));
    }
    // Deprecated IPv4-compatible ::a.b.c.d (exclude :: and ::1).
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 && !(s[6] == 0 && s[7] <= 1) {
        return Some(Ipv4Addr::new(
            u8::try_from(s[6] >> 8).unwrap_or(0),
            u8::try_from(s[6] & 0xff).unwrap_or(0),
            u8::try_from(s[7] >> 8).unwrap_or(0),
            u8::try_from(s[7] & 0xff).unwrap_or(0),
        ));
    }
    // 6to4 2002::/16 embeds IPv4 in segments 1 and 2.
    if s[0] == 0x2002 {
        return Some(Ipv4Addr::new(
            u8::try_from(s[1] >> 8).unwrap_or(0),
            u8::try_from(s[1] & 0xff).unwrap_or(0),
            u8::try_from(s[2] >> 8).unwrap_or(0),
            u8::try_from(s[2] & 0xff).unwrap_or(0),
        ));
    }
    None
}

fn is_disallowed_non_loopback_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || v4.is_documentation()
        || a == 0 // "this" network 0.0.0.0/8
        || (a == 100 && (64..=127).contains(&b)) // RFC 6598 CGNAT 100.64.0.0/10
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments 192.0.0.0/24
        || (a == 198 && (b == 18 || b == 19)) // Benchmarking 198.18.0.0/15
        || a >= 240 // Reserved / future use 240.0.0.0/4
}

fn is_disallowed_non_loopback_ipv6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    v6.is_unspecified()
        || v6.is_multicast()
        || v6.is_unique_local() // fc00::/7
        || v6.is_unicast_link_local() // fe80::/10
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001) // Local-use NAT64 64:ff9b:1::/48
        || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0xffff && s[5] == 0) // SIIT ::ffff:0:0:0/96
        || (s[0] & 0xffc0) == 0xfec0 // Deprecated site-local fec0::/10
        || (s[0] == 0x2001 && s[1] == 0x0db8) // Documentation 2001:db8::/32
        || (s[0] == 0x2001 && s[1] == 0x0000) // Teredo 2001::/32
        || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) // Discard-only 100::/64
        || (s[0] & 0xff00) == 0xff00
}

/// Strips query parameters, fragments, and embedded credentials from `raw` for safe telemetry and logs.
pub fn sanitize_url_for_log(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return "about:blank".to_owned();
    }
    if let Ok(mut parsed) = Url::parse(trimmed) {
        if parsed.scheme() == "data" {
            return "data:[redacted]".to_owned();
        }
        parsed.set_query(None);
        parsed.set_fragment(None);
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.to_string();
    }
    // Fallback for unparseable URLs: strip anything from `?` or `#` onward and hide userinfo before `@`.
    let no_frag = trimmed.split(['?', '#']).next().unwrap_or_default();
    if let Some((prefix, rest)) = no_frag.split_once("://")
        && let Some((_, host_part)) = rest.split_once('@')
    {
        return format!("{prefix}://{host_part}");
    }
    no_frag.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt as _;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct MockDns {
        responses: Mutex<VecDeque<Vec<IpAddr>>>,
    }

    impl MockDns {
        fn fixed(ips: Vec<IpAddr>) -> Self {
            Self { responses: Mutex::new(VecDeque::from([ips])) }
        }

        fn sequence(seq: Vec<Vec<IpAddr>>) -> Self {
            Self { responses: Mutex::new(VecDeque::from(seq)) }
        }
    }

    impl DnsResolver for MockDns {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, BrowserError>> + Send + 'a>> {
            Box::pin(async move {
                let mut guard = self.responses.locked();
                if guard.len() > 1 {
                    Ok(guard.pop_front().unwrap())
                } else {
                    Ok(guard.front().cloned().unwrap_or_default())
                }
            })
        }
    }

    fn public_dns() -> MockDns {
        MockDns::fixed(vec!["93.184.216.34".parse().unwrap()])
    }

    fn base_ctx() -> PolicyContext {
        PolicyContext { host_api_port: 19222, cdp_ports: vec![9222, 9223], allowed_dev_server_ports: vec![3000, 5173] }
    }

    #[tokio::test]
    async fn allows_http_https_and_about_blank_for_public_ips() {
        let ctx = base_ctx();
        let dns = public_dns();
        assert!(validate_url("about:blank", &ctx, true, &dns).await.is_ok());
        assert!(validate_url("https://example.com/path?a=1", &ctx, true, &dns).await.is_ok());
        assert!(validate_url("http://example.com:8080/", &ctx, true, &dns).await.is_ok());
    }

    #[tokio::test]
    async fn rejects_disallowed_schemes_and_top_level_data() {
        let ctx = base_ctx();
        let dns = public_dns();
        for bad in [
            "file:///etc/passwd",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "chrome-extension://abcdef/popup.html",
            "javascript:alert(1)",
            "view-source:https://example.com",
            "ftp://example.com/file",
            "data:text/html,<script>alert(1)</script>",
            "about:config",
        ] {
            assert!(validate_url(bad, &ctx, true, &dns).await.is_err(), "must reject top-level {bad}");
        }
        // Subresource `data:` rejects dangerous active MIME types and malformed URLs while allowing safe assets.
        assert!(validate_url("data:image/png;base64,AAAA", &ctx, false, &dns).await.is_ok());
        assert!(validate_url("data:text/plain,hello", &ctx, false, &dns).await.is_ok());
        for bad_sub in [
            "data:text/html,<script>alert(1)</script>",
            "data:TEXT/HTML;base64,PGgxPmg8L2gxPg==",
            "data:image/svg+xml,<svg onload=alert(1)>",
            "data:application/xhtml+xml;charset=utf-8,<html/>",
            "data:application/javascript,alert(1)",
            "data:image/png",
        ] {
            assert!(validate_url(bad_sub, &ctx, false, &dns).await.is_err(), "must reject subresource {bad_sub}");
        }
        assert!(validate_url("file:///etc/passwd", &ctx, false, &dns).await.is_err());
        assert!(validate_url("javascript:alert(1)", &ctx, false, &dns).await.is_err());
    }

    #[tokio::test]
    async fn blocks_special_ipv6_nat64_siit_and_site_local_prefixes() {
        let ctx = base_ctx();
        let dns = public_dns();
        for blocked in [
            "http://[64:ff9b:1::169.254.169.254]/",
            "http://[64:ff9b:1:abcd::1]/",
            "http://[64:ff9b:1:1:2:3:93.184.216.34]/",
            "http://[::ffff:0:169.254.169.254]/",
            "http://[::ffff:0:127.0.0.1]/",
            "http://[::ffff:0:0:1]/",
            "http://[fec0::1]/",
            "http://[feff::1]/",
        ] {
            assert!(validate_url(blocked, &ctx, true, &dns).await.is_err(), "must block special IPv6 {blocked}");
        }
        assert!(validate_url("http://[2606:2800:220:1:248:1893:25c8:1946]/", &ctx, true, &dns).await.is_ok());
        assert_eq!(parse_remote_ip("169.254.169.254"), Some("169.254.169.254".parse().unwrap()));
        assert_eq!(parse_remote_ip("[::1]"), Some("::1".parse().unwrap()));
        assert_eq!(parse_remote_ip("[fd00:ec2::254]"), Some("fd00:ec2::254".parse().unwrap()));
        assert_eq!(parse_remote_ip("[fe80::1%en0]"), Some("fe80::1".parse().unwrap()));
        assert_eq!(parse_remote_ip(""), None);
    }

    #[tokio::test]
    async fn blocks_cloud_metadata_ips_and_hostnames() {
        let ctx = base_ctx();
        let dns = public_dns();
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "http://169.254.170.2/v2/credentials",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://100.100.100.200/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://[64:ff9b::169.254.169.254]/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://metadata.google.internal./computeMetadata/v1/",
        ] {
            assert!(validate_url(url, &ctx, true, &dns).await.is_err(), "must block metadata {url}");
        }
    }

    #[tokio::test]
    async fn blocks_private_networks_and_allows_only_registered_dev_server_loopback_ports() {
        let ctx = base_ctx();
        let dns = public_dns();
        for blocked in [
            "http://10.0.0.1/",
            "http://172.16.5.10/",
            "http://192.168.1.1/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[fe80::1]/",
            "http://0.0.0.0:3000/",
            "http://127.0.0.1:8080/",
            "http://localhost:8080/",
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]:8080/",
            "http://127.0.0.1:19222/api/hello",
            "http://localhost:19222/api/hello",
            "http://127.0.0.1:9222/json",
            "http://localhost:9223/json",
        ] {
            assert!(validate_url(blocked, &ctx, true, &dns).await.is_err(), "must block {blocked}");
        }
        // Even if host API or CDP port somehow ended up in allowed_dev_server_ports, it remains blocked.
        let poisoned_ctx = PolicyContext {
            host_api_port: 19222,
            cdp_ports: vec![9222],
            allowed_dev_server_ports: vec![19222, 9222, 3000],
        };
        assert!(validate_url("http://127.0.0.1:19222/", &poisoned_ctx, true, &dns).await.is_err());
        assert!(validate_url("http://127.0.0.1:9222/", &poisoned_ctx, true, &dns).await.is_err());

        // Registered bot devServers on loopback are allowed.
        for allowed in ["http://127.0.0.1:3000/", "http://localhost:3000/app", "http://[::1]:5173/"] {
            assert!(validate_url(allowed, &ctx, true, &dns).await.is_ok(), "must allow devServer {allowed}");
        }
    }

    #[tokio::test]
    async fn defeats_dns_rebinding_across_multi_ip_and_second_layer_resolution() {
        let ctx = base_ctx();
        // Multi-A record containing one public and one private IP must be rejected.
        let mixed = MockDns::fixed(vec!["93.184.216.34".parse().unwrap(), "10.0.0.5".parse().unwrap()]);
        assert!(validate_url("https://rebind.example/app", &ctx, true, &mixed).await.is_err());

        // Simulated rebinding: first check (RPC entry) returns public IP, second check (CDP Fetch) flips to metadata/loopback.
        let rebind =
            MockDns::sequence(vec![vec!["93.184.216.34".parse().unwrap()], vec!["169.254.169.254".parse().unwrap()]]);
        assert!(validate_url("http://rebind.example/step", &ctx, true, &rebind).await.is_ok());
        assert!(validate_url("http://rebind.example/step", &ctx, true, &rebind).await.is_err());
    }

    #[test]
    fn sanitizes_urls_for_logs_and_analytics() {
        assert_eq!(
            sanitize_url_for_log("https://user:secret@example.com/oauth?code=abc&state=123#frag"),
            "https://example.com/oauth"
        );
        assert_eq!(sanitize_url_for_log("about:blank"), "about:blank");
        assert_eq!(sanitize_url_for_log("data:text/plain;base64,c2VjcmV0"), "data:[redacted]");
    }
}
