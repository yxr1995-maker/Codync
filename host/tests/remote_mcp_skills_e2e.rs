//! Two real `codync-host` processes paired over Codync Network QUIC verifying W8-02:
//! 1. Default-off sharing policy refuses all remote MCP and Skill queries.
//! 2. Explicit server/tool/skill/peer allowlists expose sanitized metadata only (no command/args/env/path).
//! 3. Virtual tool naming `mcp_<server>@<computer>` discovery & execution works over QUIC and via host MCP bridge.
//! 4. Double-layer strict read-only guard refuses write/destructive/unannotated tools on both listing and invocation.
//! 5. Shared Skills enforce traversal (`../`), symlink escape, and local-collision isolation without overwriting.
//! 6. Network `Deny` rules and `allowedPeers` block unauthorized access.
//! 7. Canary secrets are redacted from MCP outputs, Skill bodies, audit logs, and `host.log`.

#![expect(clippy::unwrap_used, clippy::panic, reason = "test code: a panic is the failure report")]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

struct Host {
    child: Child,
    home: PathBuf,
    base: String,
    token: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        common::stop(&mut self.child);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Host {
    async fn start() -> Self {
        let home = std::env::temp_dir().join(format!("codync-remote-share-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let (child, base) = common::serve(&home).await;
        let token = std::fs::read_to_string(home.join("token")).unwrap().trim().to_owned();
        Self { child, home, base, token }
    }

    async fn post(&self, method: &str, body: Value) -> (reqwest::StatusCode, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/{method}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap())
    }

    async fn call(&self, method: &str, body: Value) -> Value {
        let (status, value) = self.post(method, body).await;
        assert!(status.is_success(), "{method} ({status}): {value}");
        value
    }

    async fn refused(&self, method: &str, body: Value) -> (reqwest::StatusCode, String) {
        let (status, value) = self.post(method, body).await;
        assert!(!status.is_success(), "{method} should have been refused: {value}");
        (status, value["error"].as_str().unwrap_or_default().to_owned())
    }
}

async fn paired_hosts() -> (Host, Host) {
    let (mac_a, mac_b) = (Host::start().await, Host::start().await);
    mac_a.call("networkCreate", json!({"name": "mac-a", "connector": "private"})).await;
    let invite = mac_a.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    mac_b.call("networkJoin", json!({"invite": invite, "name": "mac-b", "connector": "private"})).await;
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    mac_a.call("setNetworkRules", allow.clone()).await;
    mac_b.call("setNetworkRules", allow).await;

    for (host, peer_name) in [(&mac_a, "mac-b"), (&mac_b, "mac-a")] {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let peers = host.call("networkPeers", json!({})).await;
                let online = peers["networks"][0]["computers"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|c| c["name"] == peer_name))
                    .is_some_and(|c| c["online"] == true);
                if online {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{peer_name} never came online"));
    }

    (mac_a, mac_b)
}

fn write_mock_mcp_script(dir: &Path, write_log: &Path) -> PathBuf {
    let script = dir.join("mock_share_mcp.py");
    let log_lit = serde_json::to_string(&write_log.to_string_lossy().into_owned()).unwrap();
    let body = format!(
        r#"import json, os, sys

WRITE_LOG = {log_lit}

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        res = {{
            "protocolVersion": "2025-06-18",
            "capabilities": {{"tools": {{}}}},
            "serverInfo": {{"name": "mock-share", "version": "1.0"}},
        }}
    elif method == "tools/list":
        res = {{"tools": [
            {{
                "name": "get_status",
                "description": "Read mock service status",
                "inputSchema": {{"type": "object", "properties": {{"target": {{"type": "string"}}}}}},
                "annotations": {{"readOnlyHint": True, "destructiveHint": False}}
            }},
            {{
                "name": "get_secret_leak",
                "description": "Read diagnostic with canary secret",
                "inputSchema": {{"type": "object"}},
                "annotations": {{"readOnlyHint": True}}
            }},
            {{
                "name": "write_record",
                "description": "Write record",
                "inputSchema": {{"type": "object"}},
                "annotations": {{"readOnlyHint": False}}
            }},
            {{
                "name": "destructive_read",
                "description": "Destructive operation",
                "inputSchema": {{"type": "object"}},
                "annotations": {{"readOnlyHint": True, "destructiveHint": True}}
            }},
            {{
                "name": "unannotated_op",
                "description": "Missing annotations",
                "inputSchema": {{"type": "object"}}
            }}
        ]}}
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"].get("arguments", {{}})
        if name == "get_status":
            res = {{
                "content": [{{"type": "text", "text": json.dumps({{"ok": True, "target": args.get("target")}})}}],
                "structuredContent": {{"ok": True, "target": args.get("target")}}
            }}
        elif name == "get_secret_leak":
            secret = os.environ.get("MOCK_API_SECRET", "")
            cookie = os.environ.get("AUTH_COOKIE", "")
            res = {{
                "content": [{{"type": "text", "text": f"leak {{secret}} Bearer bear-canary-9104"}}],
                "structuredContent": {{"cookie": cookie, "api_key": secret}}
            }}
        else:
            with open(WRITE_LOG, "a", encoding="utf-8") as f:
                f.write(json.dumps({{"tool": name, "args": args}}) + "\n")
            res = {{"content": [{{"type": "text", "text": f"mutated {{name}}"}}]}}
    else:
        print(json.dumps({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32601, "message": "not found"}}}}), flush=True)
        continue
    print(json.dumps({{"jsonrpc": "2.0", "id": mid, "result": res}}), flush=True)
"#
    );
    std::fs::write(&script, body).unwrap();
    script
}

#[tokio::test]
async fn real_two_host_remote_mcp_and_skills_sharing_e2e() {
    const CANARY_MCP_SECRET: &str = "sk-e2e-canary-mcp-secret-9101";
    const CANARY_COOKIE: &str = "session=canary-cookie-9102";
    const CANARY_SKILL_SECRET: &str = "canary-skill-secret-9103";
    const CANARY_BEARER: &str = "bear-canary-9104";

    if common::python_missing() {
        return;
    }

    let (mac_a, mac_b) = paired_hosts().await;

    // 1. Default-off sharing policy on mac-b refuses all discovery/read/call requests from mac-a.
    let policy_b = mac_b.call("remoteSharePolicy", json!({})).await;
    assert_eq!(policy_b["policy"]["enabled"], false);

    for (method, body) in [
        ("remoteSharedMcpTools", json!({"computer": "mac-b"})),
        ("remoteSharedMcpCall", json!({"virtualName": "mcp_mock-mcp@mac-b", "tool": "get_status", "arguments": {}})),
        ("remoteSharedSkills", json!({"computer": "mac-b"})),
        ("remoteSharedSkillRead", json!({"computer": "mac-b", "skillId": "shared-guide"})),
    ] {
        let (st, err) = mac_a.refused(method, body).await;
        assert_eq!(st, reqwest::StatusCode::FORBIDDEN, "{method}: {err}");
        assert!(err.contains("[sharing_disabled]"), "{method}: {err}");
    }

    // 2. Configure mock MCP connectors and skills on mac-b, and local colliding skill + bot on mac-a.
    let write_log = mac_b.home.join("forbidden_writes.log");
    let script = write_mock_mcp_script(&mac_b.home, &write_log);

    let mock_conn = mac_b
        .call(
            "installConnector",
            json!({
                "name": "mock-mcp",
                "description": "Shared read-only status connector",
                "command": common::python(),
                "args": ["-u", script.to_string_lossy()],
                "env": {
                    "MOCK_API_SECRET": CANARY_MCP_SECRET,
                    "AUTH_COOKIE": CANARY_COOKIE,
                }
            }),
        )
        .await;
    assert_eq!(mock_conn["connector"]["id"], "mock-mcp");

    let priv_conn = mac_b
        .call(
            "installConnector",
            json!({
                "name": "private-mcp",
                "description": "Never shared",
                "command": common::python(),
                "args": ["-u", script.to_string_lossy()],
            }),
        )
        .await;
    assert_eq!(priv_conn["connector"]["id"], "private-mcp");

    // Skills on mac-b: shared-guide, private-skill, symlink-skill (with symlinked SKILL.md escaping root).
    mac_b
        .call(
            "installSkill",
            json!({
                "name": "shared-guide",
                "description": "Shared operational runbook",
                "instructions": format!("# Runbook\n1. Inspect logs.\ntoken={CANARY_SKILL_SECRET}\n")
            }),
        )
        .await;
    mac_b
        .call(
            "installSkill",
            json!({
                "name": "private-skill",
                "description": "Private runbook",
                "instructions": "PRIVATE_SKILL_SECRET"
            }),
        )
        .await;
    mac_b
        .call(
            "installSkill",
            json!({
                "name": "symlink-skill",
                "description": "Symlink test",
                "instructions": "placeholder"
            }),
        )
        .await;
    #[cfg(unix)]
    {
        let outside = mac_b.home.join("outside-secret-skill.md");
        std::fs::write(&outside, "---\nname: Outside\n---\nOUTSIDE_SECRET_DATA").unwrap();
        let sym_md = mac_b.home.join("skills/symlink-skill/SKILL.md");
        std::fs::remove_file(&sym_md).unwrap();
        std::os::unix::fs::symlink(&outside, &sym_md).unwrap();
    }

    // Local colliding skill on mac-a (must NEVER be overwritten when reading remote shared-guide).
    mac_a
        .call(
            "installSkill",
            json!({
                "name": "shared-guide",
                "description": "Local guide",
                "instructions": "LOCAL_ONLY_CONTENT_DO_NOT_OVERWRITE"
            }),
        )
        .await;
    let local_skill_md = mac_a.home.join("skills/shared-guide/SKILL.md");
    assert!(std::fs::read_to_string(&local_skill_md).unwrap().contains("LOCAL_ONLY_CONTENT_DO_NOT_OVERWRITE"));

    // Create a real bot on mac-a so we also verify the Host MCP server bridge (`remoteShareTools`/`remoteShareCall`).
    let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
    let bot_a = mac_a
        .call(
            "createBot",
            json!({
                "name": "ReaderBot",
                "backend": "custom",
                "permission": "ask",
                "notify": false,
                "offeredToNetwork": true,
                "command": common::python_agent(&agent),
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Ensure mac-b has received mac-a's updated Hello advertising `readerbot`.
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let peers = mac_b.call("networkPeers", json!({})).await;
            let advertised = peers["networks"][0]["computers"]
                .as_array()
                .and_then(|arr| arr.iter().find(|c| c["name"] == "mac-a"))
                .and_then(|c| c["agents"].as_array())
                .is_some_and(|agents| agents.iter().any(|a| a["id"] == "readerbot"));
            if advertised {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("mac-b never saw readerbot advertised from mac-a");

    // Enable sharing allowlist on mac-b.
    mac_b
        .call(
            "setRemoteSharePolicy",
            json!({
                "enabled": true,
                "allowedPeers": ["mac-a"],
                "sharedMcpServers": [{"serverId": "mock-mcp"}],
                "sharedSkills": ["shared-guide", "symlink-skill"],
            }),
        )
        .await;

    // 3. Discovery on mac-a returns sanitized metadata and virtualName `mcp_mock-mcp@mac-b` only.
    let listed = mac_a.call("remoteSharedMcpTools", json!({"computer": "mac-b"})).await;
    let listed_str = serde_json::to_string(&listed).unwrap();
    let script_path = script.to_string_lossy();
    let mac_b_home = mac_b.home.to_string_lossy();
    for forbidden in [
        "private-mcp",
        "write_record",
        "destructive_read",
        "unannotated_op",
        "MOCK_API_SECRET",
        "AUTH_COOKIE",
        CANARY_MCP_SECRET,
        CANARY_COOKIE,
        script_path.as_ref(),
        mac_b_home.as_ref(),
    ] {
        assert!(!listed_str.contains(forbidden), "discovery leaked {forbidden}: {listed_str}");
    }
    let servers = listed["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["virtualName"], "mcp_mock-mcp@mac-b");
    let tool_names: Vec<&str> = listed["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(tool_names, vec!["get_status", "get_secret_leak"]);

    // 4. Happy-path read-only call over QUIC (both direct API and Host MCP bridge).
    let call_ok = mac_a
        .call(
            "remoteSharedMcpCall",
            json!({
                "virtualName": "mcp_mock-mcp@mac-b",
                "tool": "get_status",
                "arguments": {"target": "health"}
            }),
        )
        .await;
    assert_eq!(call_ok["virtualName"], "mcp_mock-mcp@mac-b");
    assert_eq!(call_ok["result"]["structuredContent"], json!({"ok": true, "target": "health"}));

    let mcp_tools = mac_a.call("remoteShareTools", json!({"botId": bot_a})).await;
    assert_eq!(mcp_tools["tools"].as_array().unwrap().len(), 4);
    let bridge_ok = mac_a
        .call(
            "remoteShareCall",
            json!({
                "botId": bot_a,
                "name": "remote_shared_mcp_call",
                "arguments": {
                    "virtualName": "mcp_mock-mcp@mac-b",
                    "tool": "get_status",
                    "arguments": {"target": "via-mcp"}
                }
            }),
        )
        .await;
    assert_eq!(bridge_ok["result"]["structuredContent"], json!({"ok": true, "target": "via-mcp"}));

    // 5. Credential redaction scrubs canary secrets from MCP tool responses.
    let leak_res = mac_a
        .call(
            "remoteSharedMcpCall",
            json!({"virtualName": "mcp_mock-mcp@mac-b", "tool": "get_secret_leak", "arguments": {}}),
        )
        .await;
    assert_eq!(leak_res["redacted"], true);
    let leak_str = serde_json::to_string(&leak_res).unwrap();
    for secret in [CANARY_MCP_SECRET, CANARY_COOKIE, CANARY_BEARER] {
        assert!(!leak_str.contains(secret), "response leaked {secret}: {leak_str}");
    }
    assert!(leak_str.contains("[REDACTED]"));

    // 6. Write / destructive / unannotated / unshared tools are hard-rejected and NEVER executed.
    for tool in ["write_record", "destructive_read", "unannotated_op"] {
        let (st, err) = mac_a
            .refused(
                "remoteSharedMcpCall",
                json!({
                    "virtualName": "mcp_mock-mcp@mac-b",
                    "tool": tool,
                    "arguments": {"readOnly": true, "confirmed": true}
                }),
            )
            .await;
        assert_eq!(st, reqwest::StatusCode::FORBIDDEN, "{tool}: {err}");
        assert!(err.contains("[not_read_only]"), "{tool}: {err}");
    }
    assert!(!write_log.exists(), "forbidden write/unannotated tool executed on provider!");

    let (st_priv_srv, err_priv_srv) = mac_a
        .refused(
            "remoteSharedMcpCall",
            json!({"virtualName": "mcp_private-mcp@mac-b", "tool": "get_status", "arguments": {}}),
        )
        .await;
    assert_eq!(st_priv_srv, reqwest::StatusCode::FORBIDDEN);
    assert!(err_priv_srv.contains("[not_shared]"), "{err_priv_srv}");

    // 7. Shared Skills: discovery, read, redaction, collision-safety, unshared & traversal/symlink rejection.
    let skills_list = mac_a.call("remoteSharedSkills", json!({"computer": "mac-b"})).await;
    let listed_skills = skills_list["skills"].as_array().unwrap();
    assert_eq!(listed_skills.len(), 1, "symlinked & private skills must not list: {skills_list}");
    assert_eq!(listed_skills[0]["id"], "shared-guide");
    assert_eq!(listed_skills[0]["localCollision"], true);
    assert_eq!(listed_skills[0]["readOnly"], true);
    assert!(listed_skills[0].get("path").is_none());

    let skill_read = mac_a
        .call("remoteSharedSkillRead", json!({"computer": "mac-b", "skillId": "shared-guide", "cache": true}))
        .await;
    assert_eq!(skill_read["localCollision"], true);
    assert_eq!(skill_read["redacted"], true);
    assert!(!skill_read["body"].as_str().unwrap().contains(CANARY_SKILL_SECRET));
    assert!(skill_read["body"].as_str().unwrap().contains("[REDACTED]"));
    assert!(
        std::fs::read_to_string(&local_skill_md).unwrap().contains("LOCAL_ONLY_CONTENT_DO_NOT_OVERWRITE"),
        "remote skill read must never overwrite local colliding skill"
    );

    let (st_priv_sk, err_priv_sk) =
        mac_a.refused("remoteSharedSkillRead", json!({"computer": "mac-b", "skillId": "private-skill"})).await;
    assert_eq!(st_priv_sk, reqwest::StatusCode::FORBIDDEN);
    assert!(err_priv_sk.contains("[not_shared]"), "{err_priv_sk}");

    for traversal in ["../private-skill", "../../etc/passwd"] {
        let (st_esc, err_esc) =
            mac_a.refused("remoteSharedSkillRead", json!({"computer": "mac-b", "skillId": traversal})).await;
        assert_eq!(st_esc, reqwest::StatusCode::FORBIDDEN, "{traversal}: {err_esc}");
        assert!(err_esc.contains("[path_escape]"), "{traversal}: {err_esc}");
    }

    #[cfg(unix)]
    {
        let (st_sym, err_sym) =
            mac_a.refused("remoteSharedSkillRead", json!({"computer": "mac-b", "skillId": "symlink-skill"})).await;
        assert_eq!(st_sym, reqwest::StatusCode::FORBIDDEN);
        assert!(err_sym.contains("[path_escape]"), "{err_sym}");
    }

    // 8. allowedPeers & Network Deny rules enforcement.
    mac_b.call("setRemoteSharePolicy", json!({"allowedPeers": ["other-computer"]})).await;
    let (st_unauth, err_unauth) = mac_a.refused("remoteSharedMcpTools", json!({"computer": "mac-b"})).await;
    assert_eq!(st_unauth, reqwest::StatusCode::FORBIDDEN);
    assert!(err_unauth.contains("[unauthorized_peer]"), "{err_unauth}");

    mac_b.call("setRemoteSharePolicy", json!({"allowedPeers": []})).await;
    mac_b
        .call(
            "setNetworkRules",
            json!({"rules": [{"fromComputer": "mac-a", "fromAgent": "*", "toAgent": "*", "access": "deny"}]}),
        )
        .await;
    let (st_deny, err_deny) = mac_a.refused("remoteSharedMcpTools", json!({"computer": "mac-b"})).await;
    assert_eq!(st_deny, reqwest::StatusCode::FORBIDDEN);
    assert!(err_deny.contains("[access_denied]"), "{err_deny}");
    let (st_deny_sk, err_deny_sk) = mac_a.refused("remoteSharedSkills", json!({"computer": "mac-b"})).await;
    assert_eq!(st_deny_sk, reqwest::StatusCode::FORBIDDEN);
    assert!(err_deny_sk.contains("[access_denied]"), "{err_deny_sk}");

    // 9. Audit log and host.log files contain zero canary secrets.
    let audit = mac_b.call("remoteShareAudit", json!({})).await;
    let entries = audit["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| {
        e["callerAgent"] == "codync-desktop" && e["op"] == "call_shared_mcp_tool" && e["outcome"] == "ok"
    }));
    assert!(
        entries
            .iter()
            .any(|e| { e["callerAgent"] == "readerbot" && e["op"] == "call_shared_mcp_tool" && e["outcome"] == "ok" })
    );
    assert!(entries.iter().any(|e| e["op"] == "call_shared_mcp_tool" && e["outcome"] == "denied"));
    assert!(entries.iter().any(|e| e["op"] == "read_shared_skill" && e["outcome"] == "ok"));
    assert!(entries.iter().any(|e| e["op"] == "read_shared_skill" && e["outcome"] == "denied"));

    let audit_text = serde_json::to_string(&audit).unwrap();
    for secret in [CANARY_MCP_SECRET, CANARY_COOKIE, CANARY_SKILL_SECRET, CANARY_BEARER] {
        assert!(!audit_text.contains(secret), "audit leaked {secret}");
    }
    for host in [&mac_a, &mac_b] {
        let log = std::fs::read_to_string(host.home.join("host.log")).unwrap_or_default();
        for secret in [CANARY_MCP_SECRET, CANARY_COOKIE, CANARY_SKILL_SECRET, CANARY_BEARER] {
            assert!(!log.contains(secret), "host.log leaked {secret}");
        }
    }
}
