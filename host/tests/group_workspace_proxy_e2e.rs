//! End-to-end tests for cross-machine group chat remote workspace file proxy (Approach 3).
//!
//! Spawns real `codync-host` instances paired over QUIC (`codync-network`, `Connector::Private`) and verifies:
//! - Room-thread-only MCP tool exposure (`groupWorkspaceTools` / `groupWorkspaceCall`) vs DM/task isolation
//! - Guard 1 (forged `caller_agent` rejected by network layer against `seen[peer].agents`)
//! - Guard 2 (`caller_agent@peer` membership, live downgrade `readWrite -> readOnly -> off`, instant revocation)
//! - Guard 3 (path traversal, symlink escape, `.env` / `*.pem` / `.git/config` / `.git/hooks`, binary rejection, SHA-256 conflicts)
//! - Rejection of caller-supplied `host_computer` / `group_id` overrides
//! - Audit logging (`workspaceAudit` + `workspace-audit.jsonl`) with zero file contents / diff plaintext
//! - Zero `inbox` / bot turn wakeups from workspace RPCs

#![expect(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

#[expect(dead_code, reason = "each test binary uses only part of common")]
mod common;

use codync_network::{
    Agent, AgentKind, Connector, Node, Reach, WorkspaceErrorCode, WorkspaceRequest, WorkspaceResponse,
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

    async fn restart(&mut self, change: impl FnOnce(&rusqlite::Connection)) {
        common::stop(&mut self.child);
        change(&rusqlite::Connection::open(self.home.join("codync.db")).unwrap());
        (self.child, self.base) = common::serve(&self.home).await;
        std::fs::read_to_string(self.home.join("token")).unwrap().trim().clone_into(&mut self.token);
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

fn insert_bound_thread(
    db: &rusqlite::Connection,
    template_bot_id: &str,
    thread_id: &str,
    host_computer: &str,
    group_id: &str,
) {
    let config_str: String =
        db.query_row("SELECT config FROM bots WHERE id = ?1", [template_bot_id], |row| row.get(0)).unwrap();
    let mut cfg: Value = serde_json::from_str(&config_str).unwrap();
    cfg["id"] = json!(thread_id);
    cfg["threadOf"] = json!(template_bot_id);
    cfg["plain"] = json!(false);
    cfg["remoteGroupWorkspace"] = json!({
        "hostComputer": host_computer,
        "groupId": group_id,
        "access": "readWrite"
    });
    let updated = serde_json::to_string(&cfg).unwrap();
    db.execute(
        "INSERT INTO bots(id, rev, deleted, config, session_id, read_rev) VALUES (?1, 1, 0, ?2, NULL, 0)",
        rusqlite::params![thread_id, updated],
    )
    .unwrap();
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

    wait_peer_agent(&desk, "laptop", "coder").await;
    wait_peer_online(&laptop, "desk").await;

    (desk, laptop, owner_bot, coder_bot, group_id, ws)
}

#[tokio::test]
async fn cross_machine_group_workspace_proxy_e2e_enforces_guards_tiers_and_audit() {
    let (desk, mut laptop, owner_bot, coder_bot, group_id, ws) = setup_two_hosts().await;
    let room_thread = format!("thread-room-{group_id}.{coder_bot}");
    let task_thread = "thread-task-isolated".to_owned();

    laptop
        .restart(|db| {
            insert_bound_thread(db, &coder_bot, &room_thread, "desk", &group_id);
            insert_bound_thread(db, &coder_bot, &task_thread, "desk", &group_id);
            let tasks = json!([{
                "id": "i-isolated",
                "title": "Isolated task",
                "brief": "x",
                "status": "done",
                "order": 1,
                "createdAt": 0,
                "thread": task_thread
            }]);
            db.execute(
                "INSERT OR REPLACE INTO kv(k, v) VALUES (?1, ?2)",
                rusqlite::params![format!("work.{coder_bot}"), tasks.to_string()],
            )
            .unwrap();
        })
        .await;
    wait_peer_online(&laptop, "desk").await;
    wait_peer_agent(&desk, "laptop", "coder").await;

    // 1. Isolation: DM bot and task thread get NO workspace tools and are refused on call.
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

    // 2. Room thread gets all 7 tools in readWrite mode.
    let tools =
        laptop.call("groupWorkspaceTools", json!({"botId": room_thread})).await["tools"].as_array().unwrap().clone();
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

    // Stale SHA-256 conflicts cleanly.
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

    // Right SHA-256 succeeds.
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

    // Delete works on regular file inside workspace.
    laptop
        .call(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_delete_file", "arguments": {"rel_path": "notes/plan.txt"}}),
        )
        .await;
    assert!(!ws.join("notes/plan.txt").exists());

    // 6. Guard 2 tier downgrade (readWrite -> readOnly -> off) enforced immediately on host even if caller binding says readWrite.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "readOnly"})).await;
    let ro_write = laptop
        .refused(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_write_file", "arguments": {"rel_path": "notes/denied.txt", "content": "x"}}),
        )
        .await;
    assert!(ro_write.contains("[access_denied]"), "{ro_write}");
    assert!(
        laptop
            .call(
                "groupWorkspaceCall",
                json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}})
            )
            .await["content"]
            .as_str()
            .unwrap()
            .contains("TOP_SECRET_LINE")
    );

    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "off"})).await;
    let off_read = laptop
        .refused(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
        )
        .await;
    assert!(off_read.contains("[access_denied]"), "{off_read}");

    // 7. Guard 2 member revocation & non-local bare name isolation.
    desk.call("updateBot", json!({"id": group_id, "remoteWorkspaceAccess": "readWrite", "members": [owner_bot]})).await;
    let removed_err = laptop
        .refused(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
        )
        .await;
    assert!(removed_err.contains("[not_group_member]"), "{removed_err}");

    // Adding a local bot named "coder" (no @laptop) must NOT grant coder@laptop access.
    let local_coder = desk.bot("coder").await;
    desk.call("updateBot", json!({"id": group_id, "members": [owner_bot, local_coder]})).await;
    let bare_err = laptop
        .refused(
            "groupWorkspaceCall",
            json!({"botId": room_thread, "name": "remote_read_file", "arguments": {"rel_path": "src/main.rs"}}),
        )
        .await;
    assert!(bare_err.contains("[not_group_member]"), "{bare_err}");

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

    // 9. Zero inbox / turn wakeups on host bots/groups from workspace RPCs.
    assert_eq!(desk.call("history", json!({"botId": owner_bot})).await["entries"].as_array().unwrap().len(), 0);
    assert_eq!(desk.call("history", json!({"botId": group_id})).await["entries"].as_array().unwrap().len(), 0);

    // Confirm peer row still intact on laptop.
    let peers = laptop.call("networkPeers", json!({})).await;
    assert_eq!(peer_row(&peers, "desk")["online"], true);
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

    // Wait for rogue to learn desk is online before issuing RPCs.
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

    // No letter ever landed in rogue's inbox either.
    assert!(rogue_inbox.try_recv().is_err());
    let _ = std::fs::remove_dir_all(rogue_dir);
}
