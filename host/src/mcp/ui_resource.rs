//! Third-party MCP `ui://` resources for the desktop's isolated MCP App frame.
//! Reads are bounded and MIME-checked; only a server's declared UI resource may be read.

use crate::hub::Hub;
use crate::mcp::tool_bridge::{ServerTarget, read_connector_resource, resolve_server, short_uri_hash};
use crate::plugins::{UiAssetError, manifest};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::sync::Arc;

pub const MAX_UI_BYTES: usize = crate::mcp::tool_bridge::MAX_UI_BYTES;

fn normalize_mime(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next().unwrap_or_default().trim();
    if base.eq_ignore_ascii_case("text/html") {
        Some("text/html")
    } else if base.eq_ignore_ascii_case("text/html+mcp") {
        Some("text/html+mcp")
    } else {
        None
    }
}

fn validate_resource_uri(uri: &str) -> Result<()> {
    manifest::validate_third_party_ui_uri(uri)
}

async fn read_raw(hub: &Arc<Hub>, target: ServerTarget, server_id: &str, uri: &str) -> Result<(String, Vec<u8>)> {
    let _ = server_id;
    #[cfg(test)]
    if let Some(reader) = crate::mcp::tool_bridge::test_reader_for(hub) {
        let tools = crate::mcp::tool_bridge::list_tools_for_call(hub, &target, server_id, "").await?;
        if !crate::mcp::tool_bridge::declared_ui_resource_with_catalog(&tools, uri) {
            bail!("the resource is not declared by this MCP server");
        }
        return reader(hub, server_id, uri);
    }

    match target {
        ServerTarget::Connector(connector) => read_connector_resource(hub, &connector, uri).await,
        ServerTarget::Plugin(plugin_id) => {
            manifest::validate_ui_uri(uri)?;
            let owner = uri.strip_prefix("ui://").and_then(|rest| rest.split_once('/')).map(|(owner, _)| owner);
            if owner != Some(plugin_id.as_str()) {
                bail!("the resource is not declared by this MCP server");
            }
            let asset = hub.plugins.read_ui_resource(hub, uri).await.map_err(|err| match err {
                UiAssetError::PayloadTooLarge(_) => anyhow::anyhow!("resource exceeds 2 MiB limit"),
                UiAssetError::InvalidPath(_) | UiAssetError::ForbiddenPath(_) => {
                    anyhow::anyhow!("invalid ui:// resource URI")
                }
                UiAssetError::NotFound(_) | UiAssetError::Internal(_) => {
                    anyhow::anyhow!("the resource is not available on this MCP server")
                }
            })?;
            Ok((asset.content_type.to_owned(), asset.bytes))
        }
    }
}

/// Validates, authorizes and reads one MCP App resource. No filesystem paths are accepted.
pub async fn read(hub: &Arc<Hub>, server_id: &str, uri: &str) -> Result<Value> {
    validate_resource_uri(uri)?;
    let target = resolve_server(hub, server_id).await?;
    let (mime, bytes) = read_raw(hub, target, server_id, uri).await?;
    // Check before decoding or copying the body: an oversized resource never leaves partial text behind.
    if bytes.len() > MAX_UI_BYTES {
        bail!("resource exceeds 2 MiB limit");
    }
    let Some(mime_type) = normalize_mime(&mime) else {
        bail!("unsupported MCP App resource MIME type");
    };
    let text = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("MCP App resource is not UTF-8"))?;
    let uri_hash = short_uri_hash(uri);
    tracing::debug!(
        server_id = server_id,
        uri_scheme = "ui",
        uri_hash = %uri_hash,
        mime_type = mime_type,
        bytes = text.len(),
        outcome = "read",
        "MCP App resource read"
    );
    Ok(json!({"contents": [{"uri": uri, "mimeType": mime_type, "text": text}]}))
}

#[cfg(test)]
#[path = "ui_resource_tests.rs"]
mod tests;
