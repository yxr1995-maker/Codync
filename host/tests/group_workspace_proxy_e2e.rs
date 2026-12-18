//! End-to-end tests for cross-machine group chat remote workspace file proxy (Approach 3).
//!
//! Spawns real `codync-host` instances paired over QUIC (`codync-network`, `Connector::Private`) and verifies:
//! - Automatic `WorkspaceSync` binding on `createBot` / `updateBot` / member removal (zero SQLite shortcuts or restarts)
//! - Real cross-machine group turn (`send` -> `@coder@laptop` -> `room_thread` -> `"group-workspace"` MCP injection -> reply)
//! - Room-thread-only MCP tool exposure (`groupWorkspaceTools` / `groupWorkspaceCall`) vs DM/task isolation
//! - Guard 1 (forged `caller_agent` rejected by network layer against `seen[peer].agents`)
//! - Guard 2 (`caller_agent@peer` membership, live downgrade `readWrite -> readOnly -> off`, instant revocation, bare-name isolation)
//! - Guard 3 (path traversal, symlink escape, `.env` / `*.pem` / `.git/config` / `.git/hooks`, binary rejection, SHA-256 conflicts)
//! - Rejection of caller-supplied `host_computer` / `group_id` overrides
//! - Audit logging (`workspaceAudit` + `workspace-audit.jsonl`) with zero file contents / diff plaintext
//! - Zero DM / chat turn wakeups from workspace RPCs or `WorkspaceSync`

#![expect(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

use codync_network::{
    Agent, AgentKind, Connector, Letter, Node, Reach, Sent, WorkspaceErrorCode, WorkspaceRequest, WorkspaceResponse,
};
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
        let home = std::env::temp_dir().join(format!("codync-gw-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let (child, base) = common::serve(&home).await;
        let token = std::fs::read_to_string(home.join("token")).unwrap().trim().to_owned();
        Self { child, home, base, token }
    }

    async fn post(&self, method: &str, body: Value) -> (bool, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/{method}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .unwrap();
        (response.status().is_success(), response.json().await.unwrap())
    }

    async fn call(&self, method: &str, body: Value) -> Value {
        let (ok, value) = self.post(method, body).await;
        assert!(ok, "{method} failed: {value}");
        value
    }

    async fn refused(&self, method: &str, body: Value) -> String {
        let (ok, value) = self.post(method, body).await;
        assert!(!ok, "{method} should have been refused: {value}");
        value["error"].as_str().unwrap_or_default().to_owned()
    }

    async fn bot(&self, name: &str) -> String {
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        let result = self
            .call(
                "createBot",
                json!({
                    "name": name, "backend": "custom", "permission": "ask", "notify": false,
                    "command": common::python_agent(&agent),
                }),
            )
            .await;
        result["bot"]["id"].as_str().unwrap().to_owned()
    }
}

fn peer_row<'a>(peers: &'a Value, name: &str) -> &'a Value {
    peers["networks"][0]["computers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("no peer named {name} in {peers}"))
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

async fn wait_room_tools(host: &Host, room_thread: &str, expected_count: usize) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let res = host.call("groupWorkspaceTools", json!({"botId": room_thread})).await;
            let tools = res["tools"].as_array().unwrap().clone();
            if tools.len() == expected_count {
                return tools;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected_count} tools on {room_thread}"))
}

async fn setup_two_hosts() -> (Host, Host, String, String, String, PathBuf) {
    let desk = Host::start().await;
    let laptop = Host::start().await;

    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    let joined = laptop.call("networkJoin", json!({"invite": invite, "name": "laptop", "connector": "private"})).await;
    assert_eq!(joined["networks"][0]["computer"], "laptop");

    let ws = desk.home.join("repo");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"TOP_SECRET_LINE\");\n}\n").unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=super-secret-env\n").unwrap();
    std::fs::write(ws.join("secret.pem"), "-----BEGIN PRIVATE KEY-----\n").unwrap();
    std::fs::write(ws.join(".git/config"), "[core]\n\trepositoryformatversion = 0\n").unwrap();
    std::fs::write(ws.join(".git/hooks/pre-commit"), "#!/bin/sh\necho hi\n").unwrap();
    std::fs::write(ws.join("bin.dat"), b"\x00\x01\x02binary\xff\xfe").unwrap();

    #[cfg(unix)]
    {
        let outside = desk.home.join("outside-secret.txt");
        std::fs::write(&outside, "outside-secret-data").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escape.txt")).unwrap();
    }

    let owner_bot = desk.bot("Owner").await;
    let coder_bot = laptop.bot("Coder").await;
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    desk.call("setNetworkRules", allow.clone()).await;
    laptop.call("setNetworkRules", allow).await;

    // Pair and discover peers before creating the group so createBot pushes WorkspaceSync over QUIC.
    wait_peer_agent(&desk, "laptop", "coder").await;
    wait_peer_online(&laptop, "desk").await;

    let group = desk
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Build Crew",
                "description": "Cross-machine workspace group",
                "members": [owner_bot, "coder@laptop"],
                "projects": [ws],
                "remoteWorkspaceAccess": "readWrite"
            }),
        )
        .await;
    let group_id = group["bot"]["id"].as_str().unwrap().to_owned();
    assert_eq!(group["bot"]["remoteWorkspaceAccess"], "readWrite");

    (desk, laptop, owner_bot, coder_bot, group_id, ws)
}

#[tokio::test]
async fn cross_machine_group_workspace_proxy_e2e_enforces_guards_tiers_and_audit() {
    let (desk, laptop, owner_bot, coder_bot, group_id, ws) = setup_two_hosts().await;
    let room_thread = format!("groupchat-{group_id}.{coder_bot}");

    // 1. Automatic WorkspaceSync via createBot exposes all 7 tools ONLY on room_thread (zero SQLite hacks).
    let tools = wait_room_tools(&laptop, &room_thread, 7).await;
    let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        tool_names,
        vec![
            "remote_list_dir",
            "remote_read_file",
            "remote_search_files",
            "remote_write_file",
            "remote_edit_file",
            "remote_delete_file",
            "remote_mkdir",
        ]
    );

    // Zero DM entries from initial WorkspaceSync.
    assert_eq!(laptop.call("history", json!({"botId": coder_bot})).await["entries"].as_array().unwrap().len(), 0);

    // Create a real local task thread on laptop via startThread API.
    let started = laptop.call("startThread", json!({"botId": coder_bot, "text": "Inspect local task"})).await;
    let task_id = started["taskId"].as_str().unwrap().to_owned();
    let task_thread = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let sync = common::snapshot(&laptop.base, &laptop.token).await;
            let bot = common::bot(&sync, &coder_bot);
            if let Some(task) =
                bot["work"].as_array().and_then(|arr| arr.iter().find(|t| t["id"] == task_id && t["status"] == "done"))
            {
                break task["thread"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("task thread never finished");

    // 2. Isolation: DM bot and real task thread get NO workspace tools and are refused on call.
    assert_eq!(laptop.call("groupWorkspaceTools", json!({"botId": coder_bot})).await["tools"], json!([]));
    assert_eq!(laptop.call("groupWorkspaceTools", json!({"botId": task_thread})).await["tools"], json!([]));
    assert!(
        laptop
            .refused("groupWorkspaceCall", json!({"botId": coder_bot, "name": "remote_list_dir", "arguments": {}}))
            .await
            .contains("group reply threads")
    );
    assert!(
        laptop
            .refused("groupWorkspaceCall", json!({"botId": task_thread, "name": "remote_list_dir", "arguments": {}}))
            .await
            .contains("group reply threads")
    );

    // Check task_thread's ACP session launch did NOT include group-workspace MCP server.
    let sync = common::snapshot(&laptop.base, &laptop.token).await;
    let coder_cwd = PathBuf::from(common::bot(&sync, &coder_bot)["cwd"].as_str().unwrap());
    let sessions_before: Vec<Value> = std::fs::read_to_string(coder_cwd.join("sessions.jsonl"))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(sessions_before.len(), 1, "expected only task_thread session so far");
    assert!(
        !sessions_before[0]["params"]["mcpServers"].as_array().unwrap().iter().any(|s| s["name"] == "group-workspace"),
        "task_thread must not receive group-workspace MCP server"
    );

    // 3. Reject caller-supplied host_computer / group_id overrides.
    for key in ["host_computer", "hostComputer", "computer", "group_id", "groupId"] {
        let mut args = json!({"rel_path": "src/main.rs"});
        args[key] = json!("forged");
        let err = laptop
            .refused("groupWorkspaceCall", json!({"botId": room_thread, "name": "remote_read_file", "arguments": args}))
            .await;
        assert!(err.contains(key), "expected {key} rejection, got {err}");
    }

    // 4. Happy-path QUIC list / read / search / mkdir / write / edit (with SHA-256 check) / delete.
    let listed = laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_list_dir", "arguments": {"rel_path": "src"}}),
        )
        .await;
    assert!(listed["entries"].as_array().unwrap().iter().any(|e| e["name"] == "main.rs"), "{listed}");

    let read = laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
        )
        .await;
    assert!(read["content"].as_str().unwrap().contains("TOP_SECRET_LINE"));
    let orig_sha = read["sha256"].as_str().unwrap().to_owned();

    let searched = laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_search_files", "arguments": {"query": "TOP_SECRET_LINE"}}),
        )
        .await;
    assert_eq!(searched["matches"][0]["relPath"], "src/main.rs");

    laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_mkdir", "arguments": {"rel_path": "notes"}}),
        )
        .await;
    assert!(ws.join("notes").is_dir());

    let wrote = laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_write_file", "arguments": {"rel_path": "notes/plan.txt", "content": "ALPHA_PLAINTEXT_TOKEN\n"}}),
        )
        .await;
    let plan_sha = wrote["sha256"].as_str().unwrap().to_owned();
    assert_eq!(std::fs::read_to_string(ws.join("notes/plan.txt")).unwrap(), "ALPHA_PLAINTEXT_TOKEN\n");

    let conflict = laptop
        .refused(
            "groupWorkspaceCall",
            json!({
                "botId": room_thread,
                "name": "remote_edit_file",
                "arguments": {
                    "rel_path": "notes/plan.txt",
                    "old_text": "ALPHA_PLAINTEXT_TOKEN",
                    "new_text": "BETA_PLAINTEXT_TOKEN",
                    "expected_sha256": orig_sha
                }
            }),
        )
        .await;
    assert!(conflict.contains("[conflict]"), "{conflict}");

    laptop
        .call(
            "groupWorkspaceCall",
            json!({
                "botId": room_thread,
                "name": "remote_edit_file",
                "arguments": {
                    "rel_path": "notes/plan.txt",
                    "old_text": "ALPHA_PLAINTEXT_TOKEN",
                    "new_text": "BETA_PLAINTEXT_TOKEN",
                    "expected_sha256": plan_sha
                }
            }),
        )
        .await;
    assert_eq!(std::fs::read_to_string(ws.join("notes/plan.txt")).unwrap(), "BETA_PLAINTEXT_TOKEN\n");

    // 5. Guard 3 rejections over real QUIC.
    for (bad_path, code) in [
        ("../outside.txt", "[path_escape]"),
        (".env", "[sensitive_path]"),
        ("secret.pem", "[sensitive_path]"),
        (".git/config", "[sensitive_path]"),
        (".git/hooks/pre-commit", "[sensitive_path]"),
        ("bin.dat", "[binary_file]"),
    ] {
        let err = laptop
            .refused(
                "groupWorkspaceCall",
                json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": bad_path}}),
            )
            .await;
        assert!(err.contains(code), "path {bad_path}: expected {code}, got {err}");
    }
    #[cfg(unix)]
    {
        let err = laptop
            .refused(
                "groupWorkspaceCall",
                json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "escape.txt"}}),
            )
            .await;
        assert!(err.contains("[path_escape]"), "got {err}");
    }
    let write_git = laptop
        .refused(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_write_file", "arguments": {"rel_path": ".git/custom-note", "content": "nope"}}),
        )
        .await;
    assert!(write_git.contains("[sensitive_path]"), "got {write_git}");

    laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_delete_file", "arguments": {"rel_path": "notes/plan.txt"}}),
        )
        .await;
    assert!(!ws.join("notes/plan.txt").exists());

    // Zero inbox / turn wakeups on host bots/groups from workspace RPCs so far.
    assert_eq!(desk.call("history", json!({"botId": owner_bot})).await["entries"].as_array().unwrap().len(), 0);
    assert_eq!(desk.call("history", json!({"botId": group_id})).await["entries"].as_array().unwrap().len(), 0);

    // 6. Real cross-machine group turn: desk sends @coder@laptop message -> laptop runs room_thread with group-workspace MCP -> replies to desk group!
    desk.call("send", json!({"botId": group_id, "text": "@coder@laptop hello from desk"})).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let hist = desk.call("history", json!({"botId": group_id})).await;
            let entries = hist["entries"].as_array().unwrap();
            if entries.iter().any(|e| {
                e["kind"] == "agent"
                    && e["data"]["author"] == "coder@laptop"
                    && e["data"]["final"] == true
                    && e["data"]["text"] == "reply: group"
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("timed out waiting for coder@laptop group reply on desk");

    // DM bot on laptop stayed completely isolated (0 entries), and owner_bot on desk stayed at 0 entries.
    assert_eq!(laptop.call("history", json!({"botId": coder_bot})).await["entries"].as_array().unwrap().len(), 0);
    assert_eq!(desk.call("history", json!({"botId": owner_bot})).await["entries"].as_array().unwrap().len(), 0);

    // room_thread's ACP session launch DID receive group-workspace MCP server.
    let sessions_after: Vec<Value> = std::fs::read_to_string(coder_cwd.join("sessions.jsonl"))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(sessions_after.len(), 2, "expected room_thread session to launch after group turn");
    assert!(
        sessions_after[1]["params"]["mcpServers"].as_array().unwrap().iter().any(|s| s["name"] == "group-workspace"),
        "room_thread must receive group-workspace MCP server: {:?}",
        sessions_after[1]
    );

    // 7. Live Guard 2 + WorkspaceSync propagation across downgrade & revocation.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "readOnly"})).await;
    let ro_tools = wait_room_tools(&laptop, &room_thread, 3).await;
    let ro_names: Vec<&str> = ro_tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(ro_names, vec!["remote_list_dir", "remote_read_file", "remote_search_files"]);
    assert!(
        laptop
            .refused(
                "groupWorkspaceCall",
                json!({"botId": room_thread, "name": "remote_write_file", "arguments": {"rel_path": "notes/denied.txt", "content": "x"}}),
            )
            .await
            .contains("read-only")
    );
    assert!(
        laptop
            .call(
                "groupWorkspaceCall",
                json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
            )
            .await["content"]
            .as_str()
            .unwrap()
            .contains("TOP_SECRET_LINE")
    );

    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "off"})).await;
    wait_room_tools(&laptop, &room_thread, 0).await;
    assert_ne!(
        laptop
            .refused(
                "groupWorkspaceCall",
                json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
            )
            .await,
        ""
    );

    // Remove coder@laptop -> WorkspaceSync revokes and forgets room_thread on laptop with zero DM noise.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "readWrite", "members": [owner_bot]})).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let err = laptop
                .refused(
                    "groupWorkspaceCall",
                    json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
                )
                .await;
            if err.contains("unknown bot") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("timed out waiting for room_thread revocation on laptop");
    assert_eq!(laptop.call("history", json!({"botId": coder_bot})).await["entries"].as_array().unwrap().len(), 0);

    // 8. Audit log records writes and denials, never file content or diff plaintext.
    let audit = desk.call("workspaceAudit", json!({})).await;
    let entries = audit["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["op"] == "write_file" && e["outcome"] == "ok"), "{audit}");
    assert!(entries.iter().any(|e| e["op"] == "edit_file" && e["outcome"] == "ok"), "{audit}");
    assert!(entries.iter().any(|e| e["outcome"] == "error"), "{audit}");
    let audit_text = serde_json::to_string(&audit).unwrap();
    for secret in ["TOP_SECRET_LINE", "ALPHA_PLAINTEXT_TOKEN", "BETA_PLAINTEXT_TOKEN", "super-secret-env"] {
        assert!(!audit_text.contains(secret), "audit leaked {secret}: {audit_text}");
    }
    let jsonl = std::fs::read_to_string(desk.home.join("workspace-audit.jsonl")).unwrap();
    assert_ne!(jsonl, "");
    for secret in ["TOP_SECRET_LINE", "ALPHA_PLAINTEXT_TOKEN", "BETA_PLAINTEXT_TOKEN", "super-secret-env"] {
        assert!(!jsonl.contains(secret), "jsonl audit leaked {secret}: {jsonl}");
    }

    let peers = laptop.call("networkPeers", json!({})).await;
    assert_eq!(peer_row(&peers, "desk")["online"], true);
}

#[tokio::test]
async fn guard2_enforces_tier_downgrade_member_revocation_and_bare_name_over_real_quic() {
    let desk = Host::start().await;
    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();

    let ws = desk.home.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(Path::new(&ws).join("hello.txt"), "hello").unwrap();

    let owner_bot = desk.bot("Owner").await;
    let group = desk
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Guard2 Group",
                "members": [owner_bot, "coder@laptop"],
                "projects": [ws],
                "remoteWorkspaceAccess": "readWrite"
            }),
        )
        .await;
    let group_id = group["bot"]["id"].as_str().unwrap().to_owned();

    let peer_dir = std::env::temp_dir().join(format!("codync-g2-node-{}", uuid::Uuid::new_v4()));
    let (peer, _inbox) = Node::start(&peer_dir, &Connector::Private).await.unwrap();
    peer.set_agents([(
        Agent { id: "coder".into(), name: "Coder".into(), about: String::new(), kind: AgentKind::Codync },
        Reach::App,
    )]);
    peer.join(&invite, "laptop").await.unwrap();
    wait_peer_agent(&desk, "laptop", "coder").await;

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(peers) = peer.peers().await
                && peers.iter().any(|p| p.name == "desk" && p.online)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();

    let read_req = || WorkspaceRequest::ReadFile {
        rel_path: "hello.txt".into(),
        offset_bytes: None,
        max_bytes: None,
        start_line: None,
        line_count: None,
    };
    let write_req = || WorkspaceRequest::WriteFile {
        rel_path: "new.txt".into(),
        content: "hi".into(),
        create_parents: None,
        expected_sha256: None,
    };

    // readWrite -> write allowed.
    let ok = peer.workspace_op("desk", "coder", &group_id, write_req()).await.unwrap();
    assert!(matches!(ok, WorkspaceResponse::Ok(_)), "{ok:?}");

    // Downgrade to readOnly -> desk rejects write even from stale caller.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "readOnly"})).await;
    let ro_write = peer.workspace_op("desk", "coder", &group_id, write_req()).await.unwrap();
    assert!(matches!(ro_write, WorkspaceResponse::Err { code: WorkspaceErrorCode::AccessDenied, .. }), "{ro_write:?}");
    let ro_read = peer.workspace_op("desk", "coder", &group_id, read_req()).await.unwrap();
    assert!(matches!(ro_read, WorkspaceResponse::Ok(_)), "{ro_read:?}");

    // Downgrade to off -> desk rejects read.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "off"})).await;
    let off_read = peer.workspace_op("desk", "coder", &group_id, read_req()).await.unwrap();
    assert!(matches!(off_read, WorkspaceResponse::Err { code: WorkspaceErrorCode::AccessDenied, .. }), "{off_read:?}");

    // Remove coder@laptop -> NotGroupMember.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "readWrite", "members": [owner_bot]})).await;
    let removed = peer.workspace_op("desk", "coder", &group_id, read_req()).await.unwrap();
    assert!(matches!(removed, WorkspaceResponse::Err { code: WorkspaceErrorCode::NotGroupMember, .. }), "{removed:?}");

    // Adding a local bot named "coder" (no @laptop) must NOT grant coder@laptop access.
    let local_coder = desk.bot("coder").await;
    desk.call("updateBot", json!({"id": group_id, "members": [owner_bot, local_coder]})).await;
    let bare = peer.workspace_op("desk", "coder", &group_id, read_req()).await.unwrap();
    assert!(matches!(bare, WorkspaceResponse::Err { code: WorkspaceErrorCode::NotGroupMember, .. }), "{bare:?}");

    let _ = std::fs::remove_dir_all(peer_dir);
}

#[tokio::test]
async fn guard1_rejects_forged_caller_agent_over_real_quic_against_host() {
    let desk = Host::start().await;
    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();

    let ws = desk.home.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(Path::new(&ws).join("hello.txt"), "hello").unwrap();

    let owner_bot = desk.bot("Owner").await;
    let group = desk
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Guard1 Group",
                "members": [owner_bot, "coder@rogue", "forged@rogue"],
                "projects": [ws],
                "remoteWorkspaceAccess": "readOnly"
            }),
        )
        .await;
    let group_id = group["bot"]["id"].as_str().unwrap().to_owned();

    let rogue_dir = std::env::temp_dir().join(format!("codync-rogue-node-{}", uuid::Uuid::new_v4()));
    let (rogue, mut rogue_inbox) = Node::start(&rogue_dir, &Connector::Private).await.unwrap();
    rogue.set_agents([(
        Agent { id: "coder".into(), name: "Coder".into(), about: String::new(), kind: AgentKind::Codync },
        Reach::App,
    )]);
    rogue.join(&invite, "rogue").await.unwrap();
    wait_peer_agent(&desk, "rogue", "coder").await;

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(peers) = rogue.peers().await
                && peers.iter().any(|p| p.name == "desk" && p.online)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();

    // Even though "forged@rogue" is in the group's members list, rogue only offers "coder", so Guard 1 rejects "forged"!
    let forged = rogue
        .workspace_op(
            "desk",
            "forged",
            &group_id,
            WorkspaceRequest::ReadFile {
                rel_path: "hello.txt".into(),
                offset_bytes: None,
                max_bytes: None,
                start_line: None,
                line_count: None,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(forged, WorkspaceResponse::Err { code: WorkspaceErrorCode::UnknownCallerAgent, .. }),
        "{forged:?}"
    );

    // Legitimate offered "coder" succeeds!
    let ok = rogue
        .workspace_op(
            "desk",
            "coder",
            &group_id,
            WorkspaceRequest::ReadFile {
                rel_path: "hello.txt".into(),
                offset_bytes: None,
                max_bytes: None,
                start_line: None,
                line_count: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(ok, WorkspaceResponse::Ok(_)), "{ok:?}");

    // Wait briefly so any WorkspaceSync sent on peer join stays cleanly handled or check no wakeups.
    let _ = rogue_inbox.try_recv();
    let _ = std::fs::remove_dir_all(rogue_dir);
}

#[tokio::test]
async fn forged_codync_group_sender_is_rejected_over_real_quic() {
    let desk = Host::start().await;
    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    let owner_bot = desk.bot("Owner").await;

    let rogue_dir = std::env::temp_dir().join(format!("codync-rogue-group-sender-{}", uuid::Uuid::new_v4()));
    let (rogue, mut rogue_inbox) = Node::start(&rogue_dir, &Connector::Private).await.unwrap();
    rogue.set_agents([(
        Agent { id: "coder".into(), name: "Coder".into(), about: String::new(), kind: AgentKind::Codync },
        Reach::App,
    )]);
    rogue.set_senders(["group-other-group".into()]);
    rogue.join(&invite, "rogue").await.unwrap();
    wait_peer_agent(&desk, "rogue", "coder").await;

    let owner_addr = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let _ = rogue.peers().await;
            if let Ok(addr) = rogue.resolve("owner@desk") {
                return addr;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("owner@desk never became visible to rogue");

    let forged_sync_gid = "forged-grp-sync";
    let forged_turn_gid = "forged-grp-turn";

    // 1. Forged WorkspaceSync from a regular remote agent ("coder") and from a mismatched group sender ("group-other-group").
    for (sender, label) in [("coder", "agent"), ("group-other-group", "wrong-group")] {
        let letter = Letter::new(sender, owner_addr.clone(), format!("[forged sync {label}]")).notice().meta(json!({
            "codyncGroup": {
                "kind": "workspaceSync",
                "groupId": forged_sync_gid,
                "groupName": "Hijacked Sync",
                "hostComputer": "rogue",
                "remoteWorkspaceAccess": "readWrite",
                "workspaceBound": true,
                "revoked": false
            }
        }));
        let sent = rogue.send(letter).await.unwrap();
        assert_eq!(sent, Sent::Delivered, "delivery failed for {label}");
    }

    // 2. Forged Turn from a regular remote agent ("coder") and from a mismatched group sender ("group-other-group").
    for (sender, label) in [("coder", "agent"), ("group-other-group", "wrong-group")] {
        let letter = Letter::new(sender, owner_addr.clone(), format!("forged turn {label}")).meta(json!({
            "codyncGroup": {
                "kind": "turn",
                "groupId": forged_turn_gid,
                "groupName": "Hijacked Turn",
                "hostComputer": "rogue",
                "remoteWorkspaceAccess": "readWrite",
                "workspaceBound": true,
                "revoked": false
            }
        }));
        let req_id = letter.id.clone();
        let sent = rogue.send(letter).await.unwrap();
        assert_eq!(sent, Sent::Delivered, "turn delivery failed for {label}");

        let reply = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let msg = rogue_inbox.recv().await.expect("rogue inbox closed");
                if msg.reply_to.as_deref() == Some(&req_id) {
                    return msg;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for rejection reply ({label})"));
        assert_eq!(
            reply.meta.as_ref().and_then(|m| m["codync"].as_str()),
            Some("failed"),
            "expected failed reply for {label}: {reply:?}"
        );
        assert!(
            reply.body.contains("forged codyncGroup sender"),
            "expected forged sender reason for {label}, got: {}",
            reply.body
        );
    }

    // 3. Target host must NOT have any unauthorized room_thread, workspace binding, or DM/turn entries.
    for gid in [forged_sync_gid, forged_turn_gid] {
        let forged_thread = format!("groupchat-{gid}.{owner_bot}");
        assert_eq!(desk.call("groupWorkspaceTools", json!({"botId": forged_thread})).await["tools"], json!([]));
        let err = desk
            .refused("groupWorkspaceCall", json!({"botId": forged_thread, "name": "remote_list_dir", "arguments": {}}))
            .await;
        assert!(err.contains("unknown bot"), "unexpected room_thread state for {gid}: {err}");
    }
    let snap = common::snapshot(&desk.base, &desk.token).await;
    let bots = snap["bots"].as_array().unwrap();
    assert!(
        !bots.iter().any(|b| b["id"].as_str().is_some_and(|id| id.contains("forged-grp-"))),
        "unauthorized room thread leaked into bots snapshot: {bots:?}"
    );
    assert_eq!(desk.call("history", json!({"botId": owner_bot})).await["entries"], json!([]));

    rogue.shutdown().await;
    let _ = std::fs::remove_dir_all(rogue_dir);
}
