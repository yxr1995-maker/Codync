//! End-to-end integration tests for the `project-blackboard` L4 plugin.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

mod common;

use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn bundled_plugin_src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/project-blackboard")
}

fn install_project_blackboard(home: &Path) {
    let src = bundled_plugin_src();
    let dest = home.join("plugins/project-blackboard");
    std::fs::create_dir_all(dest.join("bin")).unwrap();
    std::fs::create_dir_all(dest.join("ui")).unwrap();
    std::fs::copy(src.join("plugin.json"), dest.join("plugin.json")).unwrap();

    for name in ["run.sh", "plugin.py"] {
        let to = dest.join("bin").join(name);
        std::fs::copy(src.join("bin").join(name), &to).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&to).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&to, perms).unwrap();
        }
    }

    for name in ["index.html", "styles.css", "board.js", "app.js"] {
        std::fs::copy(src.join("ui").join(name), dest.join("ui").join(name)).unwrap();
    }
}

fn find_plugin(snap: &Value, id: &str) -> Value {
    snap["plugins"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["id"] == id))
        .cloned()
        .unwrap_or_else(|| panic!("plugin {id} missing from snapshot: {snap}"))
}

async fn plugins_snap(host: &common::host::Host) -> Value {
    let res =
        reqwest::Client::new().get(format!("{}/api/plugins", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.json().await.unwrap()
}

#[cfg(unix)]
fn find_plugin_pids(home: &Path) -> Vec<String> {
    let needle = home.join("plugins/project-blackboard").display().to_string();
    let out = std::process::Command::new("ps").args(["-eo", "pid=,args="]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter(|line| line.contains(&needle))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn project_blackboard_e2e_mcp_bridge_ui_fallback_lifecycle_and_orphans() {
    if common::python_missing() {
        return;
    }

    let mut host = common::host::Host::start().await;
    host.restart(install_project_blackboard).await;

    // 1. Plugin starts running with 4 MCP tools & main-nav UI bundle.
    let snap = plugins_snap(&host).await;
    let pb = find_plugin(&snap, "project-blackboard");
    assert_eq!(pb["state"], "running", "project-blackboard should be running: {pb}");
    assert_eq!(pb["tools"], json!(["board_get", "board_set_goal", "board_upsert_card", "board_move_card"]));
    let bundle_hash = pb["ui"]["bundleHash"].as_str().unwrap().to_owned();
    assert_ne!(bundle_hash, "");

    // 2. UI static assets return 200 and contain zero external URLs.
    let client = reqwest::Client::new();
    for asset in ["index.html", "styles.css", "board.js", "app.js"] {
        let resp = client
            .get(format!("{}/api/plugins/project-blackboard/ui/{bundle_hash}/{asset}", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "asset {asset} failed");
        let body = resp.text().await.unwrap();
        assert!(!body.contains("http://") && !body.contains("https://"), "external URL found in {asset}");
    }

    // 3. Create bound project workspace + group.
    let ws = host.home.join("project-ws");
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::write(ws.join("docs/spec.md"), "# Blackboard Spec\n").unwrap();

    let worker = host.fixture_bot("Worker", "history_agent.py", "").await;
    let group = host
        .call("createBot", json!({"name": "Board Group", "kind": "group", "members": [&worker], "projects": [&ws]}))
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. Real `codync-host mcp plugins --bot <group>` stdio MCP `tools/list` + `tools/call`.
    let port: u16 = host.base.rsplit(':').next().unwrap().parse().unwrap();
    let mut mcp_child = std::process::Command::new(env!("CARGO_BIN_EXE_codync-host"))
        .args(["mcp", "plugins", "--bot", &group, "--port", &port.to_string()])
        .env("CODYNC_HOME", &host.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let mut mcp_replies: Vec<Value> = Vec::new();
    {
        let mut stdin = mcp_child.stdin.take().unwrap();
        let mut stdout = BufReader::new(mcp_child.stdout.take().unwrap());
        let requests = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "board_set_goal",
                "arguments": {"goal": "交付 L4 项目黑板 MVP"}
            }}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "board_upsert_card",
                "arguments": {
                    "id": "card-01",
                    "title": "完成黑板联调",
                    "column": "in_progress",
                    "owner_bot_id": &worker,
                    "owner_name": "Worker",
                    "summary": "正在写入 SSOT",
                    "artifacts": ["docs/spec.md"]
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "board_move_card",
                "arguments": {
                    "id": "card-01",
                    "column": "blocked_waiting_user",
                    "blocker": "请拍板是否发布"
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
                "name": "board_get",
                "arguments": {}
            }}),
        ];
        // `codync-host mcp` spawns a Tokio task per stdin line, so dependent calls must wait
        // for the previous reply before sending the next request.
        for req in requests {
            writeln!(stdin, "{req}").unwrap();
            stdin.flush().unwrap();
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF from codync-host mcp plugins for req {}", req["id"]);
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["id"], req["id"], "unexpected MCP reply id: {reply}");
            assert!(reply.get("error").is_none(), "MCP JSON-RPC error for req {}: {reply}", req["id"]);
            if req["method"] == "tools/call" {
                assert_ne!(
                    reply["result"]["isError"],
                    json!(true),
                    "MCP tools/call returned isError for {}: {reply}",
                    req["params"]["name"]
                );
            }
            mcp_replies.push(reply);
        }
        drop(stdin);
    }
    let mcp_status = mcp_child.wait().unwrap();
    assert!(mcp_status.success(), "mcp plugins exited non-zero: {mcp_status:?}");

    let tools_list = mcp_replies.iter().find(|r| r["id"] == 2).unwrap()["result"]["tools"].as_array().unwrap();
    let tool_names: Vec<&str> = tools_list.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in ["board_get", "board_set_goal", "board_upsert_card", "board_move_card"] {
        assert!(tool_names.contains(&expected), "missing MCP tool {expected}: {tool_names:?}");
    }
    let mcp_get_text =
        mcp_replies.iter().find(|r| r["id"] == 6).unwrap()["result"]["content"][0]["text"].as_str().unwrap();
    let mcp_get_json: Value = serde_json::from_str(mcp_get_text).unwrap();
    assert_eq!(mcp_get_json["board"]["goal"], "交付 L4 项目黑板 MVP");
    assert_eq!(mcp_get_json["board"]["cards"][0]["column"], "blocked_waiting_user");

    // Verify `<ws>/.codync/blackboard.json` SSOT persisted on disk.
    let ssot_path = ws.join(".codync/blackboard.json");
    assert!(ssot_path.is_file(), "SSOT file missing at {}", ssot_path.display());
    let disk_board: Value = serde_json::from_str(&std::fs::read_to_string(&ssot_path).unwrap()).unwrap();
    assert_eq!(disk_board["schemaVersion"], 1);
    assert_eq!(disk_board["goal"], "交付 L4 项目黑板 MVP");
    assert_eq!(disk_board["cards"][0]["id"], "card-01");
    assert_eq!(disk_board["cards"][0]["column"], "blocked_waiting_user");
    assert_eq!(disk_board["cards"][0]["blocker"], "请拍板是否发布");
    assert_eq!(disk_board["cards"][0]["artifacts"], json!(["docs/spec.md"]));

    // 5. Bridge `workspace.readText` & `plugin.call` (`ui/call`) consistency.
    let tok = client
        .post(format!("{}/api/plugins/project-blackboard/bridge-token", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let call_bridge = |method: &'static str, params: Value| {
        let client = client.clone();
        let base = host.base.clone();
        let tok = tok.clone();
        async move {
            client
                .post(format!("{base}/api/plugins/bridge/call"))
                .header("authorization", format!("Bridge {tok}"))
                .json(&json!({"method": method, "params": params}))
                .send()
                .await
                .unwrap()
        }
    };

    let ws_read =
        call_bridge("workspace.readText", json!({"botId": &group, "relativePath": ".codync/blackboard.json"})).await;
    assert_eq!(ws_read.status(), 200);
    let ws_read_json: Value = ws_read.json().await.unwrap();
    let parsed_ws_board: Value = serde_json::from_str(ws_read_json["content"].as_str().unwrap()).unwrap();
    assert_eq!(parsed_ws_board["goal"], "交付 L4 项目黑板 MVP");

    let rpc_get = call_bridge("plugin.call", json!({"method": "board.get", "params": {"groupId": &group}})).await;
    assert_eq!(rpc_get.status(), 200);
    let rpc_get_json: Value = rpc_get.json().await.unwrap();
    assert_eq!(rpc_get_json["result"]["storage"], "workspace");
    assert_eq!(rpc_get_json["result"]["board"]["cards"][0]["column"], "blocked_waiting_user");

    // `plugin.call` `board.moveCard` moves card back to `in_progress` and updates disk SSOT.
    let rpc_move = call_bridge(
        "plugin.call",
        json!({"method": "board.moveCard", "params": {"groupId": &group, "id": "card-01", "column": "in_progress"}}),
    )
    .await;
    assert_eq!(rpc_move.status(), 200);

    let mcp_after = host.call("pluginCall", json!({"botId": &group, "name": "board_get", "arguments": {}})).await;
    assert_eq!(mcp_after["board"]["cards"][0]["column"], "in_progress");
    assert!(mcp_after["board"]["cards"][0]["blocker"].is_null());

    // `plugin.call` `board.exportHtml` renders self-contained HTML without external URLs.
    let rpc_html =
        call_bridge("plugin.call", json!({"method": "board.exportHtml", "params": {"groupId": &group}})).await;
    assert_eq!(rpc_html.status(), 200);
    let html_doc = rpc_html.json::<Value>().await.unwrap()["result"]["html"].as_str().unwrap().to_owned();
    assert!(html_doc.contains("交付 L4 项目黑板 MVP"));
    assert!(!html_doc.contains("http://") && !html_doc.contains("https://"));

    // 6. Unbound workspace fallback stores in `plugin:storage` KV (`board.<solo>`).
    let solo = host.fixture_bot("Solo", "history_agent.py", "").await;
    let solo_res = host
        .call("pluginCall", json!({"botId": &solo, "name": "board_set_goal", "arguments": {"goal": "Unbound KV Goal"}}))
        .await;
    assert_eq!(solo_res["storage"], "kv");
    let kv_get = call_bridge("storage.get", json!({"key": format!("board.{solo}")})).await;
    assert_eq!(kv_get.status(), 200);
    let kv_json: Value = kv_get.json().await.unwrap();
    assert_eq!(kv_json["found"], true);
    assert_eq!(kv_json["value"]["goal"], "Unbound KV Goal");

    // 7. Hot `disable` / `enable` / `reload`.
    let dis = client
        .post(format!("{}/api/plugins/project-blackboard/disable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), 200);
    assert_eq!(dis.json::<Value>().await.unwrap()["state"], "disabled");
    let tools_disabled = host.call("pluginTools", json!({"botId": &group})).await;
    assert!(!tools_disabled["tools"].as_array().unwrap().iter().any(|t| t["name"] == "board_get"));

    let en = client
        .post(format!("{}/api/plugins/project-blackboard/enable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), 200);
    assert_eq!(en.json::<Value>().await.unwrap()["state"], "running");

    let rel = client
        .post(format!("{}/api/plugins/project-blackboard/reload", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(rel.status(), 200);
    let rel_json: Value = rel.json().await.unwrap();
    assert_eq!(rel_json["state"], "running");
    assert_eq!(rel_json["crashCount"], 0);

    // 8. Host shutdown leaves zero orphan plugin PIDs.
    #[cfg(unix)]
    let pids = find_plugin_pids(&host.home);
    #[cfg(unix)]
    assert!(!pids.is_empty(), "expected running project-blackboard process before host stop");

    let home = host.home.clone();
    drop(host);
    #[cfg(unix)]
    {
        common::eventually("project-blackboard pids exited", Duration::from_secs(4), async || {
            pids.iter().all(|pid| !common::alive(pid))
        })
        .await;
    }
    let _ = std::fs::remove_dir_all(home);
}
