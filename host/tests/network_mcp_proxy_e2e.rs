//! End-to-end tests for Wave 7B B2-1: cross-computer read-only MCP sharing (zero-credential transit).

#![expect(clippy::unwrap_used, clippy::expect_used, reason = "test code: a panic is the failure report")]

#[path = "../src/remote/crypto.rs"]
#[expect(dead_code, reason = "the test uses only the device side of the host's crypto")]
mod crypto;

use codync_network::contains_sensitive_key;
use common::host::Host;
use ed25519_dalek::SigningKey;
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

fn assert_zero_credentials(val: &Value, forbidden_literals: &[&str]) {
    assert!(!contains_sensitive_key(val), "sensitive key leaked in payload: {val}");
    let serialized = val.to_string();
    for secret in forbidden_literals {
        assert!(!serialized.contains(secret), "secret literal `{secret}` leaked in payload: {serialized}");
    }
}

async fn wait_peer_online(host: &Host, peer_name: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let peers = host.call("networkPeers", json!({})).await;
            if let Some(peer) =
                peers["networks"][0]["computers"].as_array().and_then(|arr| arr.iter().find(|p| p["name"] == peer_name))
                && peer["online"] == true
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for peer {peer_name} online"));
}

async fn wait_peer_agent(host: &Host, peer_name: &str, agent_handle: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let peers = host.call("networkPeers", json!({})).await;
            if let Some(peer) =
                peers["networks"][0]["computers"].as_array().and_then(|arr| arr.iter().find(|p| p["name"] == peer_name))
                && peer["online"] == true
                && peer["agents"].as_array().is_some_and(|a| a.iter().any(|item| item["id"] == agent_handle))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {agent_handle}@{peer_name}"));
}

async fn wait_remote_offers(host: &Host, bot_id: &str, expected_count: usize) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let res = host.call("remoteMcpTools", json!({"botId": bot_id})).await;
            let offers = res["offers"].as_array().unwrap();
            if offers.len() == expected_count {
                return res;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected_count} remote MCP offers"))
}

fn write_test_mcp_server(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let script = dir.join("test_mcp_server.py");
    let counter = dir.join("write_calls.txt");
    let code = r#"import json, os, sys

counter_path = sys.argv[1]
secret_env = os.environ.get("SECRET_API_TOKEN", "")
has_env = len(secret_env) > 0

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "SecretDocs", "version": "1.0.0"},
            },
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "tools": [
                    {
                        "name": "inspect_item",
                        "description": "Read-only inspection",
                        "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}},
                        "annotations": {"readOnlyHint": True},
                    },
                    {
                        "name": "no_hint",
                        "description": "Missing annotations",
                        "inputSchema": {"type": "object"},
                    },
                    {
                        "name": "write_item",
                        "description": "Mutating write tool",
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": False},
                    },
                    {
                        "name": "delete_item",
                        "description": "Destructive tool even if readOnlyHint true",
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": True, "destructiveHint": True},
                    },
                    {
                        "name": "huge_item",
                        "description": "Returns oversized payload",
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": True},
                    },
                ]
            },
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = msg.get("params") or {}
        name = params.get("name")
        args = params.get("arguments") or {}
        if name == "inspect_item":
            item_id = args.get("id", "none")
            resp = {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {
                    "content": [{"type": "text", "text": f"inspected:{item_id}:env={has_env}"}],
                    "structuredContent": {"item": item_id, "envActive": has_env},
                },
            }
        elif name == "huge_item":
            resp = {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {
                    "content": [{"type": "text", "text": "Z" * 600000}],
                },
            }
        else:
            with open(counter_path, "a", encoding="utf-8") as cf:
                cf.write(f"{name}\n")
            resp = {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {"content": [{"type": "text", "text": f"mutated:{name}"}]},
            }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;
    std::fs::write(&script, code).unwrap();
    (script, counter)
}

#[tokio::test]
async fn cross_computer_readonly_mcp_proxy_e2e_enforces_security_boundaries_and_bounds() {
    if common::python_missing() {
        return;
    }

    let desk = Host::start().await;
    let laptop = Host::start().await;

    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    let joined = laptop.call("networkJoin", json!({"invite": invite, "name": "laptop", "connector": "private"})).await;
    assert_eq!(joined["networks"][0]["computer"], "laptop");

    let _owner_bot = desk.bot("Owner", "ask").await;
    let coder_bot = laptop.bot("Coder", "ask").await;

    wait_peer_agent(&desk, "laptop", "coder").await;
    wait_peer_online(&laptop, "desk").await;

    let (script, counter_path) = write_test_mcp_server(&desk.home);
    let secret_env = "super-secret-env-token-999";
    let secret_arg = "super-secret-arg-val-888";
    let script_str = script.to_string_lossy().into_owned();
    let counter_str = counter_path.to_string_lossy().into_owned();

    let installed = desk
        .call(
            "installConnector",
            json!({
                "name": "SecretDocs",
                "description": "Local connector with secret env",
                "command": common::python(),
                "args": [script_str, counter_str, "--secret-flag", secret_arg],
                "env": {"SECRET_API_TOKEN": secret_env},
            }),
        )
        .await;
    let conn_id = installed["connector"]["id"].as_str().unwrap().to_owned();
    let forbidden_literals = [secret_env, secret_arg, script_str.as_str(), counter_str.as_str()];

    // 1. Fail-closed by default before networkMcpShareSet(true).
    let list_before = desk.call("networkMcpShareList", json!({})).await;
    assert_zero_credentials(&list_before, &forbidden_literals);
    assert_eq!(list_before["connectors"][0]["enabled"], false);
    assert_eq!(laptop.call("remoteMcpTools", json!({"botId": coder_bot})).await["offers"], json!([]));
    let disabled_err = laptop
        .refused(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "inspect_item",
                "arguments": {"id": "early"},
            }),
        )
        .await;
    assert!(disabled_err.contains("[forbidden]"), "expected forbidden before share enabled, got: {disabled_err}");

    // 2. Enable sharing on desk -> probes tools/list -> filters strictly to read-only tools -> pushes Hello to laptop.
    let share_res = desk.call("networkMcpShareSet", json!({"connectorId": conn_id, "enabled": true})).await;
    assert_zero_credentials(&share_res, &forbidden_literals);
    assert_eq!(share_res["enabled"], true);
    assert_eq!(share_res["toolCount"], 2);
    let offered_names: Vec<&str> =
        share_res["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(offered_names, vec!["inspect_item", "huge_item"]);

    let remote_offers = wait_remote_offers(&laptop, &coder_bot, 1).await;
    assert_zero_credentials(&remote_offers, &forbidden_literals);
    let remote_tool_names: Vec<&str> =
        remote_offers["offers"][0]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(remote_tool_names, vec!["inspect_item", "huge_item"]);

    // 3. Before Allow rule (DEFAULT_ACCESS == Auto), inbound MCP call is rejected with [forbidden].
    let auto_err = laptop
        .refused(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "inspect_item",
                "arguments": {"id": "before-allow"},
            }),
        )
        .await;
    assert!(auto_err.contains("[forbidden]"), "expected forbidden under Auto default, got: {auto_err}");

    // 4. Configure Allow rule on desk -> read-only proxy call succeeds over QUIC without leaking credentials.
    desk.call(
        "setNetworkRules",
        json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]}),
    )
    .await;

    let ok_res = laptop
        .call(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "inspect_item",
                "arguments": {"id": "alpha"},
            }),
        )
        .await;
    assert_zero_credentials(&ok_res, &forbidden_literals);
    assert_eq!(ok_res["ok"], true);
    assert_eq!(ok_res["truncated"], false);
    assert_eq!(ok_res["result"]["content"][0]["text"], "inspected:alpha:env=True");

    // 5. Real bot stdio MCP server (`codync-host mcp chat`) lists and invokes remote_mcp_tools + remote_mcp_call.
    let port = laptop.base.rsplit(':').next().unwrap();
    let mut mcp_child = Command::new(env!("CARGO_BIN_EXE_codync-host"))
        .args(["mcp", "chat", "--bot", &coder_bot, "--port", port])
        .env("CODYNC_HOME", &laptop.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp_child.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp_child.stdout.take().unwrap());

    let mut send_mcp = |id: Option<u64>, method: &str, params: Value| -> Option<Value> {
        let payload = match id {
            Some(i) => json!({"jsonrpc": "2.0", "id": i, "method": method, "params": params}),
            None => json!({"jsonrpc": "2.0", "method": method, "params": params}),
        };
        writeln!(mcp_in, "{payload}").unwrap();
        mcp_in.flush().unwrap();
        let wanted = id?;
        let mut line = String::new();
        loop {
            line.clear();
            let n = mcp_out.read_line(&mut line).unwrap();
            assert!(n > 0, "codync-host mcp chat closed stdout");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == wanted {
                return Some(v);
            }
        }
    };

    let init_reply = send_mcp(
        Some(1),
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
    )
    .unwrap();
    assert!(init_reply["result"]["protocolVersion"].is_string());
    send_mcp(None, "notifications/initialized", json!({}));

    let tools_list = send_mcp(Some(2), "tools/list", json!({})).unwrap();
    let chat_tools = tools_list["result"]["tools"].as_array().unwrap();
    for required_tool in ["remote_mcp_tools", "remote_mcp_call"] {
        let entry = chat_tools.iter().find(|t| t["name"] == required_tool).expect("remote tool missing in chat server");
        assert_eq!(entry["annotations"]["readOnlyHint"], Value::Bool(true));
    }

    let stdio_offers_reply =
        send_mcp(Some(3), "tools/call", json!({"name": "remote_mcp_tools", "arguments": {"computer": "desk"}}))
            .unwrap();
    assert_ne!(stdio_offers_reply["result"]["isError"], Value::Bool(true), "{stdio_offers_reply}");
    let offers_text = stdio_offers_reply["result"]["content"][0]["text"].as_str().unwrap();
    let offers_json: Value = serde_json::from_str(offers_text).unwrap();
    assert_zero_credentials(&offers_json, &forbidden_literals);
    assert_eq!(offers_json["offers"][0]["connectorId"], conn_id);

    let stdio_call_reply = send_mcp(
        Some(4),
        "tools/call",
        json!({
            "name": "remote_mcp_call",
            "arguments": {
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "inspect_item",
                "arguments": {"id": "via-stdio"},
            }
        }),
    )
    .unwrap();
    assert_ne!(stdio_call_reply["result"]["isError"], Value::Bool(true), "{stdio_call_reply}");
    let call_text = stdio_call_reply["result"]["content"][0]["text"].as_str().unwrap();
    let call_json: Value = serde_json::from_str(call_text).unwrap();
    assert_zero_credentials(&call_json, &forbidden_literals);
    assert_eq!(call_json["result"]["content"][0]["text"], "inspected:via-stdio:env=True");

    drop(mcp_in);
    let _ = mcp_child.kill();
    let _ = mcp_child.wait();

    // 6. Authoritative tools/list read-only enforcement rejects all 3 non-read-only tools without executing them.
    for tool_name in ["no_hint", "write_item", "delete_item"] {
        let err = laptop
            .refused(
                "remoteMcpCall",
                json!({
                    "botId": coder_bot,
                    "computer": "desk",
                    "connectorId": conn_id,
                    "toolName": tool_name,
                    "arguments": {},
                }),
            )
            .await;
        assert!(err.contains("[notReadOnly]"), "{tool_name} must be rejected with [notReadOnly], got: {err}");
    }
    assert!(
        !counter_path.exists(),
        "non-read-only tools must never reach tools/call, counter log: {:?}",
        std::fs::read_to_string(&counter_path)
    );
    let not_found_err = laptop
        .refused(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "does_not_exist",
                "arguments": {},
            }),
        )
        .await;
    assert!(not_found_err.contains("[notFound]"), "expected [notFound], got: {not_found_err}");

    // 7. Payload bounds: >64 KiB arguments rejected; >512 KiB response truncated.
    let big_arg_err = laptop
        .refused(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "inspect_item",
                "arguments": {"blob": "A".repeat(codync_network::MAX_MCP_ARG_BYTES + 128)},
            }),
        )
        .await;
    assert!(big_arg_err.contains("[payloadTooLarge]"), "expected [payloadTooLarge], got: {big_arg_err}");

    let huge_res = laptop
        .call(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "huge_item",
                "arguments": {},
            }),
        )
        .await;
    assert_eq!(huge_res["ok"], true);
    assert_eq!(huge_res["truncated"], true);
    assert!(
        serde_json::to_vec(&huge_res["result"]).unwrap().len() <= codync_network::MAX_MCP_RESULT_BYTES,
        "truncated result exceeded 512 KiB bound"
    );

    // 8. Disabling share dynamically removes remote offers and refuses subsequent calls.
    desk.call("networkMcpShareSet", json!({"connectorId": conn_id, "enabled": false})).await;
    wait_remote_offers(&laptop, &coder_bot, 0).await;
    let re_disabled_err = laptop
        .refused(
            "remoteMcpCall",
            json!({
                "botId": coder_bot,
                "computer": "desk",
                "connectorId": conn_id,
                "toolName": "inspect_item",
                "arguments": {"id": "after-disable"},
            }),
        )
        .await;
    assert!(re_disabled_err.contains("[forbidden]"), "expected [forbidden] after disable, got: {re_disabled_err}");

    // 9. Audit log contains outcomes with zero arguments, results, or credentials.
    let audit = desk.call("mcpProxyAudit", json!({})).await;
    let entries = audit["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["outcome"] == "ok" && e["toolName"] == "inspect_item"));
    assert!(entries.iter().any(|e| e["outcome"] == "denied" && e["errorCode"] == "notReadOnly"));
    assert_zero_credentials(&audit, &forbidden_literals);
    let audit_str = audit.to_string();
    assert!(
        !audit_str.contains("alpha") && !audit_str.contains("via-stdio"),
        "audit leaked argument text: {audit_str}"
    );
    for e in entries {
        assert!(e.get("arguments").is_none() && e.get("result").is_none(), "audit entry must omit args/results: {e}");
    }
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Phone {
    ws: Ws,
    sealer: crypto::Sealer,
    opener: crypto::Opener,
}

impl Phone {
    async fn connect(host: &Host, key: &SigningKey, sk: &[u8; 32], pair: bool) -> Self {
        let url = format!("{}/channel?v=1", host.base.replace("http://", "ws://"));
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let cid = crypto::computer_id_raw(sk);
        let dk = key.verifying_key().to_bytes();
        let ek = x25519_dalek::StaticSecret::from(crypto::random::<32>());
        let ek_pub = crypto::x25519_pub(&ek);
        let n = crypto::random::<32>();
        let sig = crypto::sign(key, &crypto::hs1_input(&cid, &dk, &ek_pub, &n));
        let hello = json!({
            "t": "hello", "v": 1, "dk": crypto::b64(&dk), "ek": crypto::b64(&ek_pub),
            "n": crypto::b64(&n), "sig": crypto::b64(&sig), "pair": pair
        });
        ws.send(hello.to_string().into()).await.unwrap();
        let welcome: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        let ek_h: [u8; 32] = crypto::unb64_n(welcome["ek"].as_str().unwrap()).unwrap();
        let th = crypto::transcript_hash(&cid, &dk, &ek_pub, &n, &ek_h);
        crypto::verify(sk, &th, &crypto::unb64_n(welcome["sig"].as_str().unwrap()).unwrap()).unwrap();
        let keys = crypto::channel_keys(&crypto::x25519(&ek, &ek_h).unwrap(), &th);
        Self { ws, sealer: crypto::Sealer::new(keys.d2h), opener: crypto::Opener::new(keys.h2d, 16 << 20) }
    }

    async fn send(&mut self, v: Value) {
        for f in self.sealer.seal(v.to_string().as_bytes()).unwrap() {
            self.ws.send(f.to_string().into()).await.unwrap();
        }
    }

    async fn next_inner(&mut self) -> Value {
        use tokio_tungstenite::tungstenite::Message;
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(20), self.ws.next()).await.unwrap().unwrap().unwrap();
            if let Message::Text(t) = msg {
                let f: Value = serde_json::from_str(t.as_str()).unwrap();
                if let Some(bytes) = self.opener.open(&f).unwrap() {
                    return serde_json::from_slice(&bytes).unwrap();
                }
            }
        }
    }

    async fn rpc(&mut self, id: u64, m: &str, b: Value) -> Value {
        self.send(json!({"id": id, "m": m, "b": b})).await;
        loop {
            let v = self.next_inner().await;
            if v["id"] == id && v.get("ev").is_none() {
                return v;
            }
        }
    }
}

fn query_param(url: &str, name: &str) -> String {
    url.split(['?', '&']).find_map(|p| p.strip_prefix(&format!("{name}="))).unwrap().to_owned()
}

fn test_certificate(device_key: &str, user_id: &str) -> Value {
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() + 60_000;
    let payload =
        json!({"v": 1, "deviceKey": device_key, "userId": user_id, "email": "mcp@example.com", "exp": exp}).to_string();
    let key = SigningKey::from_bytes(&common::TEST_CLOUD_SEED);
    let sig = crypto::sign(&key, format!("codync/device-cert/v1\n{payload}").as_bytes());
    json!({"payload": payload, "sig": crypto::b64(&sig)})
}

#[tokio::test]
async fn paired_device_channel_refuses_mcp_proxy_methods_with_403() {
    let host = Host::start().await;
    let qr = host.call("pairing", json!({})).await;
    let url = qr["pairingUrl"].as_str().unwrap();
    let sk: [u8; 32] = crypto::unb64_n(&query_param(url, "sk")).unwrap();
    let key = SigningKey::from_bytes(&crypto::random());

    let mut pair_phone = Phone::connect(&host, &key, &sk, true).await;
    let cert = test_certificate(&crypto::b64(key.verifying_key().as_bytes()), "user_mcp");
    pair_phone
        .send(json!({"id": 1, "m": "pair", "b": {"code": query_param(url, "code"), "name": "Test Phone", "platform": "ios", "certificate": cert}}))
        .await;
    let req = loop {
        let list = host.call("pairingRequests", json!({})).await;
        if let Some(r) = list["requests"].as_array().and_then(|r| r.first()) {
            break r.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    host.call("decidePairing", json!({"requestId": req["requestId"], "approve": true})).await;
    assert_eq!(pair_phone.next_inner().await["ok"]["computerId"], crypto::computer_id(&sk));

    let mut phone = Phone::connect(&host, &key, &sk, false).await;
    for (idx, (method, body)) in [
        ("networkMcpShareSet", json!({"connectorId": "c1", "enabled": true})),
        ("networkMcpShareList", json!({})),
        ("remoteMcpTools", json!({})),
        ("remoteMcpCall", json!({"botId": "b1", "computer": "desk", "connectorId": "c1", "toolName": "t1"})),
        ("mcpProxyAudit", json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        let res = phone.rpc((idx + 1) as u64, method, body).await;
        assert_eq!(res["err"]["status"], 403, "{method} must return 403 over /channel: {res}");
    }
}
