//! End-to-end integration tests for the `data-charts` L4 plugin.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

mod common;

use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn bundled_plugin_src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/data-charts")
}

fn install_data_charts(home: &Path) {
    let src = bundled_plugin_src();
    let dest = home.join("plugins/data-charts");
    std::fs::create_dir_all(dest.join("bin")).unwrap();
    std::fs::create_dir_all(dest.join("ui/vendor")).unwrap();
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

    for name in ["index.html", "styles.css", "charts.js", "app.js"] {
        std::fs::copy(src.join("ui").join(name), dest.join("ui").join(name)).unwrap();
    }
    for name in ["echarts.min.js", "LICENSE-echarts.txt", "VENDOR_INFO.json"] {
        std::fs::copy(src.join("ui/vendor").join(name), dest.join("ui/vendor").join(name)).unwrap();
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
    let needle = home.join("plugins/data-charts").display().to_string();
    let out = std::process::Command::new("ps").args(["-eo", "pid=,args="]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter(|line| line.contains(&needle))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn data_charts_e2e_mcp_bridge_vendor_exports_lifecycle_and_orphans() {
    if common::python_missing() {
        return;
    }

    let mut host = common::host::Host::start().await;
    host.restart(install_data_charts).await;

    // 1. Plugin starts running with 3 MCP tools & main-nav UI bundle.
    let snap = plugins_snap(&host).await;
    let dc = find_plugin(&snap, "data-charts");
    assert_eq!(dc["state"], "running", "data-charts should be running: {dc}");
    assert_eq!(dc["tools"], json!(["chart_list", "chart_save_spec", "chart_from_csv"]));
    let bundle_hash = dc["ui"]["bundleHash"].as_str().unwrap().to_owned();
    assert_ne!(bundle_hash, "");

    // 2. UI static assets & offline vendor ECharts bundle return 200 with zero external CDNs.
    let client = reqwest::Client::new();
    for asset in ["index.html", "styles.css", "charts.js", "app.js"] {
        let resp = client
            .get(format!("{}/api/plugins/data-charts/ui/{bundle_hash}/{asset}", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "asset {asset} failed");
        let body = resp.text().await.unwrap();
        assert!(!body.contains("http://") && !body.contains("https://"), "external URL found in {asset}");
        assert!(!body.to_ascii_lowercase().contains("download="), "forbidden <a download> found in {asset}");
    }

    let vendor_resp = client
        .get(format!("{}/api/plugins/data-charts/ui/{bundle_hash}/vendor/echarts.min.js", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(vendor_resp.status(), 200);
    let vendor_bytes = vendor_resp.bytes().await.unwrap();
    assert!(vendor_bytes.len() <= 1_572_864, "echarts.min.js exceeds 1.5 MiB: {}", vendor_bytes.len());
    let vendor_str = String::from_utf8(vendor_bytes.to_vec()).unwrap();
    for forbidden in
        ["https://cdn", "http://cdn", "unpkg.com", "jsdelivr.net", "cdnjs.", "esm.sh", "echarts.apache.org"]
    {
        assert!(!vendor_str.contains(forbidden), "unexpected external URL marker {forbidden} in vendor echarts.min.js");
    }

    // 3. Create bound project workspace + group and write Chinese CSV + JSON datasets.
    let ws = host.home.join("charts-ws");
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::write(
        ws.join("reports/sales.csv"),
        "区域,品类,销售额,订单数\n华东,SaaS,128000,400\n华南,SaaS,96000,300\n华东,服务,42000,60\n华北,企业版,140000,150\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("reports/metrics.json"),
        json!({"rows": [{"module": "host", "ms": 18}, {"module": "ui", "ms": 12}]}).to_string(),
    )
    .unwrap();

    let worker = host.fixture_bot("Analyst", "history_agent.py", "").await;
    let group = host
        .call("createBot", json!({"name": "BI Group", "kind": "group", "members": [&worker], "projects": [&ws]}))
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. Strictly serialized `codync-host mcp plugins --bot <group>` stdio MCP calls.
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
                "name": "chart_from_csv",
                "arguments": {
                    "relative_path": "reports/sales.csv",
                    "id": "sales-by-region",
                    "title": "各区域销售额分布",
                    "chart_type": "bar",
                    "x_field": "区域",
                    "y_fields": ["销售额", "订单数"],
                    "agg": "sum",
                    "sort": "desc",
                    "top_n": 10
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "chart_list",
                "arguments": {}
            }}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "chart_save_spec",
                "arguments": {
                    "id": "kpi-overview",
                    "title": "核心 KPI 总览",
                    "chart_type": "kpi",
                    "columns": ["指标", "数值"],
                    "x_field": "指标",
                    "y_fields": ["数值"],
                    "data_rows": [{"指标": "总销售额", "数值": 406_000}],
                    "kpi_cards": [{"label": "总销售额", "value": 406_000, "unit": "元"}]
                }
            }}),
        ];

        for req in requests {
            writeln!(stdin, "{req}").unwrap();
            stdin.flush().unwrap();
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF from codync-host mcp plugins for req {}", req["id"]);
            let reply: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["id"], req["id"], "unexpected MCP reply id: {reply}");
            assert!(reply.get("error").is_none(), "MCP error for req {}: {reply}", req["id"]);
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
    for expected in ["chart_list", "chart_save_spec", "chart_from_csv"] {
        assert!(tool_names.contains(&expected), "missing MCP tool {expected}: {tool_names:?}");
    }

    let list_text =
        mcp_replies.iter().find(|r| r["id"] == 4).unwrap()["result"]["content"][0]["text"].as_str().unwrap();
    let list_json: Value = serde_json::from_str(list_text).unwrap();
    assert_eq!(list_json["charts"][0]["id"], "sales-by-region");

    let csv_spec_path = ws.join(".codync/charts/sales-by-region.chart.json");
    assert!(csv_spec_path.is_file(), "chart spec missing at {}", csv_spec_path.display());
    let csv_spec: Value = serde_json::from_str(&std::fs::read_to_string(&csv_spec_path).unwrap()).unwrap();
    assert_eq!(csv_spec["schemaVersion"], 1);
    assert_eq!(csv_spec["dataRows"][0]["区域"], "华东");
    assert_eq!(csv_spec["dataRows"][0]["销售额"], 170_000.0);

    // 5. Bridge `workspace.listFiles` (data + .codync/charts), `readText`, `writeText`, `chart.exportHtml`, `chart.savePng`.
    let tok = client
        .post(format!("{}/api/plugins/data-charts/bridge-token", host.base))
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

    let data_scan = call_bridge(
        "workspace.listFiles",
        json!({"botId": &group, "extensions": ["csv", "tsv", "json"], "maxDepth": 4}),
    )
    .await;
    assert_eq!(data_scan.status(), 200);
    let data_scan_json: Value = data_scan.json().await.unwrap();
    let data_paths: Vec<&str> =
        data_scan_json["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(data_paths.contains(&"reports/sales.csv"), "missing sales.csv in {data_paths:?}");
    assert!(data_paths.contains(&"reports/metrics.json"), "missing metrics.json in {data_paths:?}");

    let charts_scan = call_bridge(
        "workspace.listFiles",
        json!({"botId": &group, "prefix": ".codync/charts", "extensions": ["json"], "maxDepth": 2}),
    )
    .await;
    assert_eq!(charts_scan.status(), 200);
    let charts_scan_json: Value = charts_scan.json().await.unwrap();
    let chart_paths: Vec<&str> =
        charts_scan_json["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(chart_paths.contains(&".codync/charts/sales-by-region.chart.json"));
    assert!(chart_paths.contains(&".codync/charts/kpi-overview.chart.json"));

    let ws_read = call_bridge(
        "workspace.readText",
        json!({"botId": &group, "relativePath": ".codync/charts/sales-by-region.chart.json"}),
    )
    .await;
    assert_eq!(ws_read.status(), 200);

    let svg_payload = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"40\"><rect width=\"120\" height=\"40\"/></svg>";
    let ws_write_svg = call_bridge(
        "workspace.writeText",
        json!({"botId": &group, "relativePath": ".codync/charts/sales-by-region.svg", "content": svg_payload}),
    )
    .await;
    assert_eq!(ws_write_svg.status(), 200);
    assert!(ws.join(".codync/charts/sales-by-region.svg").is_file());

    let rpc_html = call_bridge(
        "plugin.call",
        json!({"method": "chart.exportHtml", "params": {"groupId": &group, "id": "sales-by-region", "svg": svg_payload}}),
    )
    .await;
    assert_eq!(rpc_html.status(), 200);
    let html_doc = rpc_html.json::<Value>().await.unwrap()["result"]["html"].as_str().unwrap().to_owned();
    assert!(html_doc.contains("各区域销售额分布"));
    assert!(html_doc.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""));

    let ws_write_html = call_bridge(
        "workspace.writeText",
        json!({"botId": &group, "relativePath": ".codync/charts/sales-by-region-report.html", "content": &html_doc}),
    )
    .await;
    assert_eq!(ws_write_html.status(), 200);
    assert!(ws.join(".codync/charts/sales-by-region-report.html").is_file());

    // Valid 1x1 PNG base64 written via `chart.savePng`
    let valid_png_data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let rpc_png = call_bridge(
        "plugin.call",
        json!({"method": "chart.savePng", "params": {"groupId": &group, "chartId": "sales-by-region", "dataUrl": valid_png_data_url}}),
    )
    .await;
    assert_eq!(rpc_png.status(), 200);
    let png_res: Value = rpc_png.json().await.unwrap();
    assert_eq!(png_res["result"]["ok"], true);
    assert_eq!(png_res["result"]["relativePath"], ".codync/charts/sales-by-region.png");
    let png_disk = std::fs::read(ws.join(".codync/charts/sales-by-region.png")).unwrap();
    assert!(png_disk.starts_with(b"\x89PNG\r\n\x1a\n"));

    // 6. Unbound workspace fallback stores in plugin KV (`storage == "kv"`).
    let solo = host.fixture_bot("Solo", "history_agent.py", "").await;
    let solo_res = host
        .call(
            "pluginCall",
            json!({
                "botId": &solo,
                "name": "chart_save_spec",
                "arguments": {
                    "id": "solo-kpi",
                    "title": "Solo KV Chart",
                    "chart_type": "kpi",
                    "kpi_cards": [{"label": "Tasks", "value": 7}]
                }
            }),
        )
        .await;
    assert_eq!(solo_res["storage"], "kv");
    let solo_list = host.call("pluginCall", json!({"botId": &solo, "name": "chart_list", "arguments": {}})).await;
    assert_eq!(solo_list["storage"], "kv");
    assert_eq!(solo_list["charts"][0]["id"], "solo-kpi");

    // 7. Hot `disable` / `enable` / `reload`.
    let dis = client
        .post(format!("{}/api/plugins/data-charts/disable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), 200);
    assert_eq!(dis.json::<Value>().await.unwrap()["state"], "disabled");
    let tools_disabled = host.call("pluginTools", json!({"botId": &group})).await;
    assert!(!tools_disabled["tools"].as_array().unwrap().iter().any(|t| t["name"] == "chart_list"));

    let en = client
        .post(format!("{}/api/plugins/data-charts/enable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(en.status(), 200);
    assert_eq!(en.json::<Value>().await.unwrap()["state"], "running");

    let rel = client
        .post(format!("{}/api/plugins/data-charts/reload", host.base))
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
    assert!(!pids.is_empty(), "expected running data-charts process before host stop");

    let home = host.home.clone();
    drop(host);
    #[cfg(unix)]
    {
        common::eventually("data-charts pids exited", Duration::from_secs(4), async || {
            pids.iter().all(|pid| !common::alive(pid))
        })
        .await;
    }
    let _ = std::fs::remove_dir_all(home);
}
