//! Zero-credential cross-computer read-only MCP proxy types, validation, bounds, and trait.

use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub const MAX_MCP_ARG_BYTES: usize = 64 * 1024;
pub const MAX_MCP_RESULT_BYTES: usize = 512 * 1024;
pub const MCP_CALL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_CONCURRENT_MCP_OPS_PER_PEER: usize = 4;

pub const MAX_OFFERED_MCPS: usize = 32;
pub const MAX_MCP_TOOLS_PER_CONNECTOR: usize = 64;
pub const MAX_MCP_DESC_BYTES: usize = 512;
pub const MAX_MCP_SCHEMA_BYTES: usize = 8 * 1024;
const MAX_MCP_NAME_BYTES: usize = 128;
const MAX_MCP_REQUEST_ID_BYTES: usize = 64;

/// A sanitized read-only tool advertised by a peer computer for an enabled shared connector.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolSummary {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub read_only: bool,
}

/// Sanitized metadata of a shared MCP connector offered in `Hello`.
/// Deliberately omits all credentials and transport config (`command`, `args`, `env`, `headers`, `url`, `oauth`, `token`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferedMcp {
    pub connector_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolSummary>,
}

/// Outbound/inbound QUIC request to invoke one read-only MCP tool on a peer computer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProxyRequest {
    pub request_id: String,
    pub caller_agent: String,
    pub connector_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpProxyErrorCode {
    Unauthorized,
    Forbidden,
    NotFound,
    NotReadOnly,
    PayloadTooLarge,
    Timeout,
    Unavailable,
    Internal,
}

impl McpProxyErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "notFound",
            Self::NotReadOnly => "notReadOnly",
            Self::PayloadTooLarge => "payloadTooLarge",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
        }
    }
}

/// QUIC response from a peer computer for an `McpCall`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProxyResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<McpProxyErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub truncated: bool,
}

impl McpProxyResponse {
    pub fn ok(result: Value, truncated: bool) -> Self {
        Self { ok: true, result: Some(result), error_code: None, error: None, truncated }
    }

    pub fn err(code: McpProxyErrorCode, message: impl Into<String>) -> Self {
        Self { ok: false, result: None, error_code: Some(code), error: Some(message.into()), truncated: false }
    }
}

/// Authenticated peer context passed to [`McpProxyHandler::handle`].
pub struct McpRequestContext {
    pub peer: EndpointId,
    pub peer_name: String,
    pub request: McpProxyRequest,
}

/// Host handler invoked for authenticated `Request::McpCall` calls.
pub trait McpProxyHandler: Send + Sync {
    fn handle<'a>(&'a self, ctx: McpRequestContext) -> Pin<Box<dyn Future<Output = McpProxyResponse> + Send + 'a>>;
}

pub fn truncate_utf8(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let end = (0..=max_bytes).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
        text.truncate(end);
    }
}

fn valid_id(s: &str, max_bytes: usize, allow_slash: bool) -> bool {
    !s.is_empty()
        && s.len() <= max_bytes
        && !s.contains('\0')
        && !s.chars().any(char::is_whitespace)
        && !s.chars().any(char::is_control)
        && (allow_slash || !s.contains('/'))
}

pub fn valid_caller_agent(agent: &str) -> bool {
    valid_id(agent, crate::wire::MAX_ADDRESS, false) && !agent.contains('@')
}

/// Validates wire-level bounds on an [`McpProxyRequest`] before handing it to the host handler.
pub fn check_mcp_request(req: &McpProxyRequest) -> Result<(), (McpProxyErrorCode, String)> {
    if !valid_id(&req.request_id, MAX_MCP_REQUEST_ID_BYTES, false) {
        return Err((McpProxyErrorCode::Internal, "invalid MCP requestId".into()));
    }
    if !valid_caller_agent(&req.caller_agent) {
        return Err((McpProxyErrorCode::Unauthorized, "invalid caller_agent".into()));
    }
    if !valid_id(&req.connector_id, MAX_MCP_NAME_BYTES, false) {
        return Err((McpProxyErrorCode::NotFound, "invalid connectorId".into()));
    }
    if !valid_id(&req.tool_name, MAX_MCP_NAME_BYTES, true) {
        return Err((McpProxyErrorCode::NotFound, "invalid toolName".into()));
    }
    let arg_bytes = serde_json::to_vec(&req.arguments)
        .map_err(|_| (McpProxyErrorCode::Internal, "invalid arguments payload".to_owned()))?;
    if arg_bytes.len() > MAX_MCP_ARG_BYTES {
        return Err((McpProxyErrorCode::PayloadTooLarge, format!("MCP arguments exceed {MAX_MCP_ARG_BYTES} bytes")));
    }
    Ok(())
}

/// Recursively checks that a JSON value contains no sensitive config/credential keys.
pub fn contains_sensitive_key(value: &Value) -> bool {
    const FORBIDDEN: [&str; 12] = [
        "env",
        "headers",
        "command",
        "args",
        "url",
        "oauth",
        "token",
        "secret",
        "password",
        "authorization",
        "api_key",
        "apikey",
    ];
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            FORBIDDEN.contains(&lower.as_str()) || contains_sensitive_key(v)
        }),
        Value::Array(items) => items.iter().any(contains_sensitive_key),
        _ => false,
    }
}

fn bounded_tool(mut tool: McpToolSummary) -> Option<McpToolSummary> {
    if !tool.read_only || !valid_id(&tool.name, MAX_MCP_NAME_BYTES, true) {
        return None;
    }
    truncate_utf8(&mut tool.description, MAX_MCP_DESC_BYTES);
    if let Some(schema) = &tool.input_schema {
        let too_big = serde_json::to_vec(schema).map_or(true, |b| b.len() > MAX_MCP_SCHEMA_BYTES);
        if too_big || !schema.is_object() || contains_sensitive_key(schema) {
            tool.input_schema = None;
        }
    }
    Some(tool)
}

/// Bounds and filters a peer's or local host's offered MCPs so only read-only tools within wire limits remain.
pub fn bound_offered_mcps(mcps: Vec<OfferedMcp>) -> Vec<OfferedMcp> {
    let mut out = Vec::new();
    for mut mcp in mcps {
        if out.len() >= MAX_OFFERED_MCPS {
            break;
        }
        if !valid_id(&mcp.connector_id, MAX_MCP_NAME_BYTES, false) || mcp.name.trim().is_empty() {
            continue;
        }
        let start = mcp.name.len() - mcp.name.trim_start().len();
        if start > 0 {
            mcp.name.drain(..start);
        }
        let trimmed_len = mcp.name.trim_end().len();
        mcp.name.truncate(trimmed_len);
        truncate_utf8(&mut mcp.name, MAX_MCP_NAME_BYTES);
        truncate_utf8(&mut mcp.description, MAX_MCP_DESC_BYTES);
        mcp.tools = mcp.tools.into_iter().filter_map(bounded_tool).take(MAX_MCP_TOOLS_PER_CONNECTOR).collect();
        out.push(mcp);
    }
    out
}

/// Caps serialized JSON result to at most `max_bytes`, returning `(value, truncated)`.
pub fn cap_result_bytes(value: Value, max_bytes: usize) -> (Value, bool) {
    if serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() <= max_bytes) {
        return (value, false);
    }
    let mut preview = value
        .get("content")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find_map(|item| item.get("text").and_then(Value::as_str)))
        .map_or_else(|| value.to_string(), str::to_owned);
    let budget = max_bytes.saturating_sub(256);
    truncate_utf8(&mut preview, budget);
    let mut wrapped = json!({
        "content": [{"type": "text", "text": preview}],
        "truncated": true,
    });
    while serde_json::to_vec(&wrapped).is_ok_and(|bytes| bytes.len() > max_bytes) && !preview.is_empty() {
        let next_len = preview.len() / 2;
        truncate_utf8(&mut preview, next_len);
        wrapped = json!({
            "content": [{"type": "text", "text": preview}],
            "truncated": true,
        });
    }
    (wrapped, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Request, Response};

    #[test]
    fn hello_without_offered_mcps_deserializes_to_empty_vec() {
        let key = iroh::SecretKey::from_bytes(&[7u8; 32]);
        let (roster, _) = crate::roster::Roster::create(&key, "desk".into(), iroh::EndpointAddr::new(key.public()), 0);
        let legacy = json!({
            "type": "hello",
            "roster": roster,
            "agents": []
        });
        let req: Request = serde_json::from_value(legacy.clone()).expect("legacy request hello");
        assert!(matches!(req, Request::Hello { offered_mcps, .. } if offered_mcps.is_empty()));
        let resp: Response = serde_json::from_value(legacy).expect("legacy response hello");
        assert!(matches!(resp, Response::Hello { offered_mcps, .. } if offered_mcps.is_empty()));
    }

    #[test]
    fn mcp_request_and_response_wire_roundtrip_contains_no_sensitive_keys() {
        let offer = OfferedMcp {
            connector_id: "conn-1".into(),
            name: "Docs".into(),
            description: "Read-only docs".into(),
            tools: vec![McpToolSummary {
                name: "search".into(),
                description: "Search docs".into(),
                input_schema: Some(json!({"type": "object", "properties": {"q": {"type": "string"}}})),
                read_only: true,
            }],
        };
        let offer_json = serde_json::to_value(&offer).expect("serialize offer");
        assert!(!contains_sensitive_key(&offer_json));

        let req = Request::McpCall(McpProxyRequest {
            request_id: "req-1".into(),
            caller_agent: "coder".into(),
            connector_id: "conn-1".into(),
            tool_name: "search".into(),
            arguments: json!({"q": "rust"}),
        });
        let encoded = serde_json::to_vec(&req).expect("serialize req");
        let decoded: Request = serde_json::from_slice(&encoded).expect("deserialize req");
        assert!(matches!(decoded, Request::McpCall(r) if r.connector_id == "conn-1" && r.tool_name == "search"));

        let resp =
            Response::McpResult(McpProxyResponse::ok(json!({"content": [{"type": "text", "text": "ok"}]}), false));
        let encoded_resp = serde_json::to_vec(&resp).expect("serialize resp");
        let resp_val: Value = serde_json::from_slice(&encoded_resp).expect("parse resp json");
        assert!(!contains_sensitive_key(&resp_val));
        let decoded_resp: Response = serde_json::from_slice(&encoded_resp).expect("deserialize resp");
        assert!(matches!(decoded_resp, Response::McpResult(r) if r.ok && !r.truncated));
    }

    #[test]
    fn bound_offered_mcps_enforces_limits_and_readonly_only() {
        let huge_schema = json!({"type": "object", "properties": {"x": {"description": "a".repeat(9000)}}});
        let offered = (0..40)
            .map(|i| OfferedMcp {
                connector_id: format!("conn-{i}"),
                name: format!("Connector {i}"),
                description: "d".repeat(600),
                tools: vec![
                    McpToolSummary {
                        name: "write_tool".into(),
                        description: "write".into(),
                        input_schema: None,
                        read_only: false,
                    },
                    McpToolSummary {
                        name: "read_tool".into(),
                        description: "r".repeat(600),
                        input_schema: Some(huge_schema.clone()),
                        read_only: true,
                    },
                ],
            })
            .collect();
        let bounded = bound_offered_mcps(offered);
        assert_eq!(bounded.len(), MAX_OFFERED_MCPS);
        assert_eq!(bounded[0].description.len(), MAX_MCP_DESC_BYTES);
        assert_eq!(bounded[0].tools.len(), 1);
        assert_eq!(bounded[0].tools[0].name, "read_tool");
        assert_eq!(bounded[0].tools[0].description.len(), MAX_MCP_DESC_BYTES);
        assert!(bounded[0].tools[0].input_schema.is_none());
    }

    #[test]
    fn check_mcp_request_rejects_oversized_args_and_bad_caller() {
        let big = McpProxyRequest {
            request_id: "req-1".into(),
            caller_agent: "coder".into(),
            connector_id: "conn-1".into(),
            tool_name: "read".into(),
            arguments: json!({"text": "x".repeat(MAX_MCP_ARG_BYTES + 10)}),
        };
        let err = check_mcp_request(&big).unwrap_err();
        assert_eq!(err.0, McpProxyErrorCode::PayloadTooLarge);

        let bad_caller = McpProxyRequest {
            request_id: "req-2".into(),
            caller_agent: "coder@desk".into(),
            connector_id: "conn-1".into(),
            tool_name: "read".into(),
            arguments: json!({}),
        };
        let err = check_mcp_request(&bad_caller).unwrap_err();
        assert_eq!(err.0, McpProxyErrorCode::Unauthorized);
    }

    #[test]
    fn cap_result_bytes_truncates_large_payload() {
        let large = json!({"content": [{"type": "text", "text": "z".repeat(MAX_MCP_RESULT_BYTES + 1024)}]});
        let (capped, truncated) = cap_result_bytes(large, MAX_MCP_RESULT_BYTES);
        assert!(truncated);
        assert!(serde_json::to_vec(&capped).expect("serialize").len() <= MAX_MCP_RESULT_BYTES);
    }
}
