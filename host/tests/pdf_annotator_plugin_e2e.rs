//! End-to-end integration tests for the `pdf-annotator` L4 plugin.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

mod common;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::fmt::Write as _;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn bundled_plugin_src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/pdf-annotator")
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ty.is_file() {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn install_pdf_annotator(home: &Path) {
    let src = bundled_plugin_src();
    let dest = home.join("plugins/pdf-annotator");
    std::fs::create_dir_all(dest.join("bin")).unwrap();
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

    copy_dir_recursive(&src.join("ui"), &dest.join("ui"));
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(out, "{b:02x}");
    }
    out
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
    let needle = home.join("plugins/pdf-annotator").display().to_string();
    let out = std::process::Command::new("ps").args(["-eo", "pid=,args="]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter(|line| line.contains(&needle))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

fn send_mcp_step(stdin: &mut impl std::io::Write, stdout: &mut impl std::io::BufRead, req: &Value) -> Value {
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
    reply
}

#[tokio::test]
async fn pdf_annotator_e2e_mime_mcp_bridge_lossless_and_orphans() {
    if common::python_missing() {
        return;
    }

    let mut host = common::host::Host::start().await;
    host.restart(install_pdf_annotator).await;
    let client = reqwest::Client::new();

    // 1. Plugin starts running with 3 MCP tools and main-nav slot.
    let snap = plugins_snap(&host).await;
    let pa = find_plugin(&snap, "pdf-annotator");
    assert_eq!(pa["state"], "running", "pdf-annotator should be running: {pa}");
    assert_eq!(pa["tools"], json!(["pdf_list_annotations", "pdf_add_annotation", "pdf_resolve_annotation"]));
    let bundle_hash = pa["ui"]["bundleHash"].as_str().unwrap().to_owned();
    assert_ne!(bundle_hash, "");

    // 2. Static UI assets + offline pdfjs-dist vendor MIME & zero external URL checks.
    for asset in ["index.html", "styles.css", "annotator.js", "app.js"] {
        let resp = client
            .get(format!("{}/api/plugins/pdf-annotator/ui/{bundle_hash}/{asset}", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "asset {asset} failed");
        let body = resp.text().await.unwrap();
        assert!(!body.contains("http://") && !body.contains("https://"), "external URL found in {asset}");
    }

    for js_asset in ["vendor/pdf.min.mjs", "vendor/pdf.worker.min.mjs"] {
        let resp = client
            .get(format!("{}/api/plugins/pdf-annotator/ui/{bundle_hash}/{js_asset}", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "vendor js {js_asset} failed");
        let ctype = resp.headers().get("content-type").unwrap().to_str().unwrap();
        assert!(
            ctype.contains("application/javascript"),
            "expected application/javascript MIME for {js_asset}, got {ctype}"
        );
        let cc = resp.headers().get("cache-control").unwrap().to_str().unwrap();
        assert!(cc.contains("immutable"), "expected immutable cache-control, got {cc}");
        let bytes = resp.bytes().await.unwrap();
        assert!(!bytes.is_empty());
    }

    for bin_asset in ["vendor/cmaps/Adobe-GB1-UCS2.bcmap", "vendor/standard_fonts/FoxitFixed.pfb"] {
        let resp = client
            .get(format!("{}/api/plugins/pdf-annotator/ui/{bundle_hash}/{bin_asset}", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "vendor binary {bin_asset} failed");
        let ctype = resp.headers().get("content-type").unwrap().to_str().unwrap();
        assert_eq!(ctype, "application/octet-stream");
        let bytes = resp.bytes().await.unwrap();
        assert!(!bytes.is_empty());
    }

    // 3. Create bound workspace with a PDF file and record exact original bytes + sha256.
    let ws = host.home.join("pdf-ws");
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    let orig_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n";
    let pdf_path = ws.join("docs/spec.pdf");
    std::fs::write(&pdf_path, orig_pdf).unwrap();
    let expected_pdf_sha = sha256_hex(orig_pdf);
    let expected_sidecar_hash = &sha256_hex(b"docs/spec.pdf")[..12];
    let expected_sidecar_rel = format!(".codync/pdf-annotations/spec-{expected_sidecar_hash}.annotations.json");

    let worker = host.fixture_bot("Worker", "history_agent.py", "").await;
    let group = host
        .call(
            "createBot",
            json!({"name": "PDF Review Group", "kind": "group", "members": [&worker], "projects": [&ws]}),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. Serialized `codync-host mcp plugins --bot <group>` MCP add -> resolve -> list lifecycle.
    let port: u16 = host.base.rsplit(':').next().unwrap().parse().unwrap();
    let mut mcp_child = std::process::Command::new(env!("CARGO_BIN_EXE_codync-host"))
        .args(["mcp", "plugins", "--bot", &group, "--port", &port.to_string()])
        .env("CODYNC_HOME", &host.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let (list_tools_reply, list_doc_reply, list_all_reply) = {
        let mut stdin = mcp_child.stdin.take().unwrap();
        let mut stdout = BufReader::new(mcp_child.stdout.take().unwrap());

        send_mcp_step(
            &mut stdin,
            &mut stdout,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        );
        let list_tools_reply = send_mcp_step(
            &mut stdin,
            &mut stdout,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        );

        let add_reply = send_mcp_step(
            &mut stdin,
            &mut stdout,
            &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "pdf_add_annotation",
                "arguments": {
                    "relative_path": "docs/spec.pdf",
                    "page": 2,
                    "kind": "highlight",
                    "rects": [[0.12, 0.25, 0.45, 0.04]],
                    "quote": "并发上限默认调整为 50",
                    "comment": "确认超过上限时是否返回 429"
                }
            }}),
        );
        let add_json: Value =
            serde_json::from_str(add_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let ann_id = add_json["annotation"]["id"].as_str().unwrap().to_owned();
        assert_eq!(add_json["sidecar"]["pdfSha256"], expected_pdf_sha);

        send_mcp_step(
            &mut stdin,
            &mut stdout,
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "pdf_resolve_annotation",
                "arguments": {
                    "relative_path": "docs/spec.pdf",
                    "id": &ann_id,
                    "status": "resolved",
                    "reply": "已确认超限统一返回 429 并附 Retry-After"
                }
            }}),
        );

        let list_doc_reply = send_mcp_step(
            &mut stdin,
            &mut stdout,
            &json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "pdf_list_annotations",
                "arguments": {"relative_path": "docs/spec.pdf", "status": "resolved"}
            }}),
        );
        let list_all_reply = send_mcp_step(
            &mut stdin,
            &mut stdout,
            &json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
                "name": "pdf_list_annotations",
                "arguments": {}
            }}),
        );
        drop(stdin);
        (list_tools_reply, list_doc_reply, list_all_reply)
    };
    let mcp_status = mcp_child.wait().unwrap();
    assert!(mcp_status.success(), "mcp plugins exited non-zero: {mcp_status:?}");

    let tool_names: Vec<&str> =
        list_tools_reply["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in ["pdf_list_annotations", "pdf_add_annotation", "pdf_resolve_annotation"] {
        assert!(tool_names.contains(&expected), "missing MCP tool {expected}: {tool_names:?}");
    }

    let doc_json: Value =
        serde_json::from_str(list_doc_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(doc_json["resolvedCount"], 1);
    assert_eq!(doc_json["annotations"][0]["replies"][0]["text"], "已确认超限统一返回 429 并附 Retry-After");

    let all_json: Value =
        serde_json::from_str(list_all_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(all_json["documents"][0]["relativePath"], "docs/spec.pdf");

    // Verify sidecar file on disk & lossless original PDF bytes.
    let sidecar_disk_path = ws.join(&expected_sidecar_rel);
    assert!(sidecar_disk_path.is_file(), "sidecar missing at {}", sidecar_disk_path.display());
    let disk_sidecar: Value = serde_json::from_str(&std::fs::read_to_string(&sidecar_disk_path).unwrap()).unwrap();
    assert_eq!(disk_sidecar["schemaVersion"], 1);
    assert_eq!(disk_sidecar["pdfSha256"], expected_pdf_sha);
    assert_eq!(std::fs::read(&pdf_path).unwrap(), orig_pdf, "original PDF was modified!");

    // 5. Bridge `workspace.listFiles`, `workspace.readBinary` (`data` base64 field & 404), `plugin.call`, `workspace.writeText`.
    let tok = client
        .post(format!("{}/api/plugins/pdf-annotator/bridge-token", host.base))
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

    let pdf_scan =
        call_bridge("workspace.listFiles", json!({"botId": &group, "extensions": ["pdf"], "maxDepth": 5})).await;
    assert_eq!(pdf_scan.status(), 200);
    let pdf_scan_json: Value = pdf_scan.json().await.unwrap();
    assert_eq!(pdf_scan_json["files"][0]["relativePath"], "docs/spec.pdf");

    let bin_res = call_bridge("workspace.readBinary", json!({"botId": &group, "relativePath": "docs/spec.pdf"})).await;
    assert_eq!(bin_res.status(), 200);
    let bin_json: Value = bin_res.json().await.unwrap();
    assert_eq!(bin_json["encoding"], "base64");
    assert_eq!(bin_json["bytes"], orig_pdf.len());
    let decoded_pdf = STANDARD.decode(bin_json["data"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_pdf, orig_pdf);

    let bin_missing =
        call_bridge("workspace.readBinary", json!({"botId": &group, "relativePath": "docs/missing.pdf"})).await;
    assert_eq!(bin_missing.status(), 404);

    let rpc_md = call_bridge(
        "plugin.call",
        json!({"method": "pdf.exportMarkdown", "params": {"groupId": &group, "relativePath": "docs/spec.pdf"}}),
    )
    .await;
    assert_eq!(rpc_md.status(), 200);
    let md_body = rpc_md.json::<Value>().await.unwrap()["result"]["content"].as_str().unwrap().to_owned();
    assert!(md_body.contains("确认超过上限时是否返回 429"));

    let rpc_html = call_bridge(
        "plugin.call",
        json!({"method": "pdf.exportHtml", "params": {"groupId": &group, "relativePath": "docs/spec.pdf"}}),
    )
    .await;
    assert_eq!(rpc_html.status(), 200);
    let html_body = rpc_html.json::<Value>().await.unwrap()["result"]["content"].as_str().unwrap().to_owned();
    assert!(!html_body.contains("http://") && !html_body.contains("https://"));

    let write_html = call_bridge(
        "workspace.writeText",
        json!({"botId": &group, "relativePath": ".codync/pdf-annotations/spec-review.html", "content": &html_body}),
    )
    .await;
    assert_eq!(write_html.status(), 200);
    assert!(ws.join(".codync/pdf-annotations/spec-review.html").is_file());

    // 6. Unbound workspace fallback uses KV storage.
    let solo = host.fixture_bot("Solo", "history_agent.py", "").await;
    let solo_add = host
        .call(
            "pluginCall",
            json!({
                "botId": &solo,
                "name": "pdf_add_annotation",
                "arguments": {"relative_path": "solo/note.pdf", "page": 1, "comment": "Solo KV 批注"}
            }),
        )
        .await;
    assert_eq!(solo_add["storage"], "kv");
    let solo_list = host
        .call(
            "pluginCall",
            json!({"botId": &solo, "name": "pdf_list_annotations", "arguments": {"relative_path": "solo/note.pdf"}}),
        )
        .await;
    assert_eq!(solo_list["storage"], "kv");
    assert_eq!(solo_list["total"], 1);

    // 7. Hot disable / enable / reload.
    let dis = client
        .post(format!("{}/api/plugins/pdf-annotator/disable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), 200);
    assert_eq!(dis.json::<Value>().await.unwrap()["state"], "disabled");

    let en = client
        .post(format!("{}/api/plugins/pdf-annotator/enable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), 200);
    assert_eq!(en.json::<Value>().await.unwrap()["state"], "running");

    let rel = client
        .post(format!("{}/api/plugins/pdf-annotator/reload", host.base))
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
    assert!(!pids.is_empty(), "expected running pdf-annotator process before host stop");

    let home = host.home.clone();
    drop(host);
    #[cfg(unix)]
    {
        common::eventually("pdf-annotator pids exited", Duration::from_secs(4), async || {
            pids.iter().all(|pid| !common::alive(pid))
        })
        .await;
    }
    let _ = std::fs::remove_dir_all(home);
}
