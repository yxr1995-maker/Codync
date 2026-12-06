//! Custom connectors: a command line or a URL the user describes and names.

use super::{Connector, add_connector, connectors, ensure_name_available, oauth, unique_id};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::collections::BTreeMap;

/// A connector you describe yourself: a command line or an https URL.
pub async fn add_custom_connector(store: &crate::store::Store, b: &Value) -> Result<Value> {
    let name =
        b["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("`name` is required"))?;
    let all = connectors(store)?;
    ensure_name_available(name, &all, None)?;
    let c = custom(name, b, &all).await?;
    add_connector(store, c)
}

/// Installs a custom remote connector from a user-approved request. Values arrive only from the
/// local approval sheet; a model's tool arguments carry names and choices, never credentials.
pub async fn request_custom_connector(store: &crate::store::Store, b: &Value) -> Result<Value> {
    let name =
        b["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("`name` is required"))?;
    if name.chars().count() > 80 {
        bail!("`name` is too long");
    }
    let description = b["description"].as_str().unwrap_or_default().trim().to_owned();
    if description.chars().count() > 400 {
        bail!("`description` is too long");
    }
    let url = b["url"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("`url` is required"))?;
    validate_url(url)?;
    let auth = b["auth"].as_str().or_else(|| b["authMode"].as_str()).unwrap_or("none");
    let headers = custom_headers(b.get("headers"))?;
    let all = connectors(store)?;
    ensure_name_available(name, &all, None)?;
    let mut c = Connector {
        id: unique_id(name, &all.iter().map(|c| c.id.clone()).collect::<Vec<_>>()),
        name: name.to_owned(),
        description,
        registry_name: None,
        command: None,
        args: vec![],
        env: BTreeMap::new(),
        url: Some(url.to_owned()),
        headers,
        oauth: None,
        auth_revision: String::new(),
    };
    if super::header_auth_enabled(Some(store)) && super::has_credential_header(&c.headers) {
        c.oauth = None;
        c.new_auth_revision();
    }
    let header_auth = match auth {
        "header" => {
            if c.headers.is_empty() {
                bail!("`headers` is required");
            }
            c.new_auth_revision();
            true
        }
        "none" => {
            if !c.headers.is_empty() {
                bail!("`auth` none sends no headers");
            }
            false
        }
        _ => bail!("`auth` is none or header; OAuth connectors are added in Extensions"),
    };
    let verify = Some(super::verify::probe_remote_headers(url, &c.headers).await?);
    let connector = add_connector(store, c)?;
    Ok(serde_json::json!({"connector": connector, "headerAuth": header_auth, "verify": verify}))
}

fn custom_headers(value: Option<&Value>) -> Result<BTreeMap<String, String>> {
    let Some(value) = value else { return Ok(BTreeMap::new()) };
    let fields = value.as_object().ok_or_else(|| anyhow!("`headers` must be an object"))?;
    if fields.len() > 16 {
        bail!("`headers` is too long");
    }
    let mut headers = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    for (key, value) in fields {
        let name =
            reqwest::header::HeaderName::from_bytes(key.as_bytes()).map_err(|_| anyhow!("Invalid header name"))?;
        if !seen.insert(name.as_str().to_owned()) {
            bail!("Header names must be unique ignoring case");
        }
        if matches!(
            name.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "upgrade"
                | "proxy-authenticate"
                | "te"
                | "trailer"
                | "set-cookie"
                | "forwarded"
                | "x-forwarded-for"
                | "x-forwarded-host"
                | "x-forwarded-proto"
                | "mcp-session-id"
        ) || name.as_str().starts_with("codync-")
        {
            bail!("`header name` is not allowed");
        }
        let value = value
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= super::MAX_CREDENTIAL_BYTES)
            .ok_or_else(|| anyhow!("`header` values are strings of at most 65536 bytes"))?;
        reqwest::header::HeaderValue::from_str(value)
            .map_err(|_| anyhow!("`header` values cannot contain CR or LF"))?;
        headers.insert(key.clone(), value.to_owned());
    }
    Ok(headers)
}

/// A connector from `{command, args?, env?}` or `{url, headers?}`. A command without
/// `args` is split like a shell would (quotes work).
pub(super) async fn custom(name: &str, b: &Value, all: &[Connector]) -> Result<Connector> {
    let map = |v: &Value| -> BTreeMap<String, String> {
        v.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect()
    };
    let mut c = Connector {
        id: unique_id(name, &all.iter().map(|c| c.id.clone()).collect::<Vec<_>>()),
        name: name.to_owned(),
        description: b["description"].as_str().unwrap_or_default().to_owned(),
        registry_name: None,
        command: None,
        args: vec![],
        env: map(&b["env"]),
        url: None,
        headers: map(&b["headers"]),
        oauth: None,
        auth_revision: String::new(),
    };
    let url =
        ["url", "serverUrl", "httpUrl"].iter().find_map(|k| b[*k].as_str()).map(str::trim).filter(|s| !s.is_empty());
    if let Some(url) = url {
        validate_url(url)?;
        let auth_mode = b["authMode"].as_str().map(str::trim);
        match auth_mode {
            Some("header") => {
                if c.headers.is_empty() {
                    bail!("`authMode` header requires `headers`");
                }
                c.oauth = None;
                c.new_auth_revision();
            }
            Some("oauth") => {
                if c.headers.keys().any(|key| key.eq_ignore_ascii_case("authorization")) {
                    bail!("`Authorization` is set by sign-in, not by header auth");
                }
                c.oauth = Some(oauth::OAuth::default());
            }
            Some("none") => {
                if !c.headers.is_empty() {
                    bail!("`authMode` none sends no headers");
                }
                c.oauth = None;
            }
            Some(_) => bail!("`authMode` is header, oauth or none"),
            None if super::header_auth_enabled(None) && super::has_credential_header(&c.headers) => {
                // The user supplied the credential header: ask the server nothing and never
                // replace it with an OAuth grant. This is the header-auth escape from the lock.
                c.oauth = None;
                c.new_auth_revision();
            }
            None => {
                if oauth::required(url, &c.headers).await {
                    c.oauth = Some(oauth::OAuth::default());
                }
            }
        }
        c.url = Some(url.to_owned());
        return Ok(c);
    }
    let line = b["command"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("give a command or a URL"))?;
    (c.command, c.args) = super::command_line::split_command(line, b.get("args"))?;
    Ok(c)
}

pub(crate) fn validate_url(raw: &str) -> Result<()> {
    let url = reqwest::Url::parse(raw).map_err(|_| anyhow!("Invalid remote URL"))?;
    let loopback = url.host_str().is_some_and(|h| {
        h == "localhost" || h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    });
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback) || url.host_str().is_none() {
        bail!("Use HTTPS, or HTTP on a loopback address");
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        bail!("Remote URLs cannot contain user information or a fragment");
    }
    if let Some(ip) = url.host().and_then(|h| match h {
        url::Host::Ipv4(ip) => Some(std::net::IpAddr::V4(ip)),
        url::Host::Ipv6(ip) => Some(std::net::IpAddr::V6(ip)),
        url::Host::Domain(_) => None,
    }) {
        reject_remote_ip(ip, url.scheme() == "http" && loopback)?;
    }
    Ok(())
}

pub(crate) fn reject_remote_ip(ip: std::net::IpAddr, loopback: bool) -> Result<()> {
    use std::net::IpAddr::{V4, V6};
    let forbidden = match ip {
        V4(addr) => forbidden_v4(addr),
        V6(addr) => {
            let segments = addr.segments();
            let last = [segments[6], segments[7]];
            let mapped = std::net::Ipv4Addr::new(
                (last[0] >> 8) as u8,
                (last[0] & 0xff) as u8,
                (last[1] >> 8) as u8,
                (last[1] & 0xff) as u8,
            );
            addr.is_unspecified()
                || addr.is_loopback()
                || addr.is_multicast()
                || addr.is_unicast_link_local()
                || (segments[0] & 0xfe00 == 0xfc00)
                || (segments[0] == 0x2001 && segments[1] == 0x0db8)
                || (segments[0] == 0
                    && segments[1] == 0
                    && segments[2] == 0
                    && segments[3] == 0
                    && segments[4] == 0
                    && segments[5] == 0xffff
                    && forbidden_v4(mapped))
        }
    };
    if forbidden && !loopback {
        bail!("Remote URLs cannot name a private, reserved or local address");
    }
    Ok(())
}

fn forbidden_v4(addr: std::net::Ipv4Addr) -> bool {
    let [first, second, third, _] = addr.octets();
    addr.is_unspecified()
        || addr.is_loopback()
        || addr.is_private()
        || addr.is_link_local()
        || addr.is_multicast()
        || addr.is_broadcast()
        || (first == 100 && (0b0100_0000..=0b0111_1111).contains(&second))
        || (first == 192 && second == 0)
        || (first == 192 && second == 0 && third == 2)
        || (first == 198 && (second == 18 || second == 19))
        || (first == 198 && second == 51 && third == 100)
        || (first == 203 && second == 0 && third == 113)
        || first >= 240
}

pub(crate) async fn ensure_public_host(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).map_err(|_| anyhow!("Invalid remote URL"))?;
    let host = parsed.host_str().ok_or_else(|| anyhow!("Invalid remote URL"))?.to_owned();
    if let Some(ip) = parsed.host().and_then(|h| match h {
        url::Host::Ipv4(ip) => Some(std::net::IpAddr::V4(ip)),
        url::Host::Ipv6(ip) => Some(std::net::IpAddr::V6(ip)),
        url::Host::Domain(_) => None,
    }) {
        let loopback = parsed.scheme() == "http" && (host == "localhost" || ip.is_loopback());
        return reject_remote_ip(ip, loopback);
    }
    let mut found = false;
    for address in tokio::net::lookup_host((host.as_str(), 443)).await? {
        found = true;
        reject_remote_ip(address.ip(), parsed.scheme() == "http" && address.ip().is_loopback())?;
    }
    if !found {
        bail!("Remote URL host did not resolve to a usable address");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{devices::Caller, dispatch};
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::Store;
    use serde_json::json;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn duplicate_install_preserves_credentials_and_bot_assignments() {
        let dir = std::env::temp_dir().join(format!("codync-duplicate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let hub = Hub::new(store, "test".into(), Identity::load_or_create(&dir).unwrap(), "token".into(), 0);
        let first = dispatch(
            &hub,
            &Caller::Local,
            "installConnector",
            json!({
                "name": "Local server", "command": "node", "args": ["server.js"],
                "env": {"TOKEN": "original-secret"}
            }),
        )
        .await
        .unwrap();
        let id = first["connector"]["id"].as_str().unwrap();
        for (bot, on) in [("uses-server", vec![id]), ("unrelated", vec![])] {
            hub.store
                .save_bot(
                    &serde_json::from_value(json!({
                        "id": bot, "name": bot, "backend": "claude", "cwd": dir,
                        "connectors": on
                    }))
                    .unwrap(),
                )
                .unwrap();
        }
        let before = connectors(&hub.store).unwrap();
        let sealed = hub.store.kv_read("connectors").unwrap();
        let error = dispatch(
            &hub,
            &Caller::Local,
            "installConnector",
            json!({
                "name": "  Local server  ", "command": "/opt/node/bin/node", "args": [],
                "env": {"TOKEN": "replacement-secret"}
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("already installed"), "{error}");
        assert_eq!(connectors(&hub.store).unwrap(), before);
        assert_eq!(hub.store.kv_read("connectors").unwrap(), sealed, "no vault rewrite");
        assert_eq!(hub.store.bot("uses-server").unwrap().unwrap().config.connectors, [id]);
        assert_eq!(hub.store.bot("unrelated").unwrap().unwrap().config.connectors, Vec::<String>::new());
        assert!(!error.to_string().contains("secret"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_prepared_duplicate_is_rejected_when_it_reaches_the_write_lock() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        // Both requests saw the empty list before either finished preparing its connector.
        let first = custom("Server", &json!({"command": "node first.js"}), &[]).await.unwrap();
        let second = custom("Server", &json!({"command": "node second.js"}), &[]).await.unwrap();
        add_connector(&store, first.clone()).unwrap();
        let sealed = store.kv_read("connectors").unwrap();
        assert!(add_connector(&store, second).unwrap_err().to_string().contains("already installed"));
        assert_eq!(connectors(&store).unwrap(), [first]);
        assert_eq!(store.kv_read("connectors").unwrap(), sealed);
    }

    #[tokio::test]
    async fn a_duplicate_name_is_rejected_before_contacting_a_remote() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        add_custom_connector(&store, &json!({"name": "Existing", "command": "node server.js"})).await.unwrap();
        let before = connectors(&store).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let contacts = Arc::new(AtomicUsize::new(0));
        let count = contacts.clone();
        let remote = axum::Router::new().fallback(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { axum::http::StatusCode::UNAUTHORIZED }
        });
        let server = tokio::spawn(async move { axum::serve(listener, remote).await });
        let error = add_custom_connector(&store, &json!({"name": "Existing", "url": format!("http://{address}/mcp")}))
            .await
            .unwrap_err();
        server.abort();
        assert!(error.to_string().contains("already installed"), "{error}");
        assert_eq!(contacts.load(Ordering::SeqCst), 0);
        assert_eq!(connectors(&store).unwrap(), before);
    }

    #[tokio::test]
    async fn an_existing_remote_or_registry_name_cannot_be_reused_by_a_custom_install() {
        for registry_name in [None, Some("io.example/server".to_owned())] {
            let store = Store::open(Path::new(":memory:")).unwrap();
            let mut existing = custom("Hosted", &json!({"command": "unused"}), &[]).await.unwrap();
            existing.command = None;
            existing.url = Some("https://example.invalid/mcp".into());
            existing.headers.insert("Authorization".into(), "Bearer saved-secret".into());
            existing.oauth = Some(oauth::OAuth::default());
            existing.registry_name = registry_name;
            add_connector(&store, existing.clone()).unwrap();
            let error =
                add_custom_connector(&store, &json!({"name": "Hosted", "command": "node new.js"})).await.unwrap_err();
            assert!(error.to_string().contains("already installed"));
            assert_eq!(connectors(&store).unwrap(), [existing]);
        }
    }

    #[tokio::test]
    async fn distinct_names_can_share_a_slug_and_imports_keep_their_existing_behavior() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let first = add_custom_connector(&store, &json!({"name": "A B", "command": "node a.js"})).await.unwrap();
        let second = add_custom_connector(&store, &json!({"name": "A-B", "command": "node b.js"})).await.unwrap();
        assert_ne!(first["id"], second["id"]);
        super::super::import_connectors(&store, r#"{"mcpServers":{"A B":{"command":"node c.js"}}}"#).await.unwrap();
        assert_eq!(connectors(&store).unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_rejected_api_key_is_header_auth_not_an_oauth_lock() {
        super::super::clear_header_auth_disabled();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(|| async { axum::http::StatusCode::UNAUTHORIZED })).await
        });
        let store = Store::open(Path::new(":memory:")).unwrap();
        for (index, header) in ["X-API-Key", "X-Goog-Api-Key", "X-Auth-Token", "Api-Key"].into_iter().enumerate() {
            add_custom_connector(
                &store,
                &json!({"name":format!("Keyed-{index}"), "url":format!("http://{address}/mcp"),
                    "headers":{header:"private"}}),
            )
            .await
            .unwrap();
            let c = connectors(&store).unwrap().into_iter().find(|c| c.name == format!("Keyed-{index}")).unwrap();
            assert!(c.oauth.is_none(), "{header} must not be replaced by an OAuth grant");
            assert_ne!(c.auth_revision, "");
            assert_eq!(c.headers[header], "private");
        }
        add_custom_connector(
            &store,
            &json!({"name":"Ordinary", "url":format!("http://{address}/mcp"), "headers":{"X-New":"hint"}}),
        )
        .await
        .unwrap();
        let ordinary = connectors(&store).unwrap().into_iter().find(|c| c.name == "Ordinary").unwrap();
        assert!(ordinary.oauth.is_some(), "an ordinary header must still require sign-in");
        server.abort();
        let _ = server.await;
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;
    use crate::market::is_credential_header;
    use serde_json::json;
    #[test]
    fn reserved_and_private_urls_are_rejected() {
        for url in [
            "https://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/mcp",
            "https://192.168.1.1/mcp",
            "https://172.16.0.1/mcp",
            "https://100.64.0.1/mcp",
            "https://0.0.0.0/mcp",
            "https://[fc00::1]/mcp",
            "https://[fe80::1]/mcp",
            "https://[::ffff:169.254.169.254]/mcp",
            "https://224.0.0.1/mcp",
        ] {
            assert!(validate_url(url).is_err(), "{url} must be rejected");
        }
    }

    #[test]
    fn credential_header_names_cover_services_without_catching_ordinary_headers() {
        for name in super::super::credential_header_names() {
            assert!(is_credential_header(name), "{name}");
            assert!(is_credential_header(&name.to_ascii_uppercase()), "{name}");
        }
        for name in ["X-New", "x-mode", "content-type", "X-Goog-Api-Key-Extra"] {
            assert!(!is_credential_header(name), "{name}");
        }
    }

    #[tokio::test]
    async fn custom_urls_reject_deceptive_loopbacks_before_discovery() {
        super::super::clear_header_auth_disabled();
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        for url in [
            "http://localhost.example.com/mcp",
            "http://127.0.0.1.example.com/mcp",
            "https://user:password@example.com/mcp",
            "https://example.com/mcp#fragment",
            "file:///tmp/mcp",
        ] {
            assert!(add_custom_connector(&store, &json!({"name":"Remote","url":url})).await.is_err(), "{url}");
            assert_eq!(connectors(&store).unwrap(), Vec::<Connector>::new());
        }
    }
}
