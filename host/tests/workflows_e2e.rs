//! Workflow create, save, conflict and a run that does not need an agent.

use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn graph() -> Value {
    let raw = include_str!("fixtures/workflow-graph.json");
    serde_json::from_str(raw).expect("valid JSON")
}

#[tokio::test]
async fn a_manual_run_finishes_and_a_stale_save_conflicts() {
    let host = common::host::Host::start().await;
    let created = host.call("createWorkflow", json!({"title": "Morning"})).await;
    let id = created["workflow"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["workflow"]["revision"], 1);
    assert_eq!(created["workflow"]["enabled"], true);
    assert!(created["workflow"]["graph"]["nodes"].as_array().unwrap().iter().any(|n| n["kind"] == "trigger"));

    let saved = host.call("saveWorkflowGraph", json!({"id": id, "baseRevision": 1, "graph": graph()})).await;
    assert_eq!(saved["ok"], true);
    let revision = saved["revision"].as_i64().unwrap();

    let stale = host.call("saveWorkflowGraph", json!({"id": id, "baseRevision": 1, "graph": graph()})).await;
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["conflict"], true);
    assert_eq!(stale["workflow"]["revision"], revision);

    let empty = host.call("createWorkflow", json!({"title": "Empty", "graph": {"nodes": [], "edges": []}})).await;
    let empty_id = empty["workflow"]["id"].as_str().unwrap();
    let refused = host.refused("startWorkflowRun", json!({"id": empty_id, "requestId": "empty-1"})).await;
    assert!(refused.contains("Add a trigger first"), "{refused}");

    let run = host.call("startWorkflowRun", json!({"id": id, "requestId": "run-1"})).await;
    let run_id = run["run"]["id"].as_str().unwrap().to_owned();
    let finished = wait_done(&host, &run_id).await;
    assert_eq!(finished["run"]["status"], "done", "{finished}");
    let steps = finished["run"]["steps"].as_array().unwrap();
    assert!(steps.iter().any(|s| s["kind"] == "prompt" && s["status"] == "done"));
    assert!(steps.iter().any(|s| s["kind"] == "output" && s["status"] == "done"));

    let again = host.call("startWorkflowRun", json!({"id": id, "requestId": "run-1"})).await;
    assert_eq!(again["run"]["id"], run_id, "the same request id returns the same run");

    host.call("setWorkflowEnabled", json!({"id": id, "enabled": false})).await;
    let manual = host.call("startWorkflowRun", json!({"id": id, "requestId": "run-2"})).await;
    assert_ne!(manual["run"]["id"], run_id);
    let _ = wait_done(&host, manual["run"]["id"].as_str().unwrap()).await;

    let hello = host.call("hello", json!({})).await;
    assert_eq!(hello["workflows"], true);
}

#[tokio::test]
async fn an_approval_waits_until_someone_decides() {
    let host = common::host::Host::start().await;
    let created = host.call("createWorkflow", json!({"title": "Check"})).await;
    let id = created["workflow"]["id"].as_str().unwrap();
    let graph = json!({
        "nodes": [
            {"id": "t", "kind": "trigger", "at": {"x": 80, "y": 80}, "fields": {"trigger": "manual"}},
            {"id": "a", "kind": "approval", "at": {"x": 480, "y": 80}, "fields": {"question": "Ship it?"}}
        ],
        "edges": [{"id": "t>a:text", "from": "t", "to": "a", "type": "text"}]
    });
    host.call("saveWorkflowGraph", json!({"id": id, "baseRevision": 1, "graph": graph})).await;
    let run = host.call("startWorkflowRun", json!({"id": id, "requestId": "approve-1"})).await;
    let run_id = run["run"]["id"].as_str().unwrap();
    let waiting = wait_status(&host, run_id, "approval").await;
    let step = waiting["run"]["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "approval").unwrap();
    host.call("decideWorkflowStep", json!({"stepId": step["id"], "approved": true})).await;
    let done = wait_done(&host, run_id).await;
    assert_eq!(done["run"]["status"], "done", "{done}");
}

#[tokio::test]
async fn a_late_rejection_leaves_the_run_going() {
    let host = common::host::Host::start().await;
    let created = host.call("createWorkflow", json!({"title": "Twice"})).await;
    let id = created["workflow"]["id"].as_str().unwrap();
    let graph = json!({
        "nodes": [
            {"id": "t", "kind": "trigger", "at": {"x": 80, "y": 80}, "fields": {"trigger": "manual"}},
            {"id": "a", "kind": "approval", "at": {"x": 480, "y": 80}, "fields": {"question": "First?"}},
            {"id": "b", "kind": "approval", "at": {"x": 880, "y": 80}, "fields": {"question": "Second?"}}
        ],
        "edges": [
            {"id": "t>a:text", "from": "t", "to": "a", "type": "text"},
            {"id": "a>b:text", "from": "a", "to": "b", "type": "text"}
        ]
    });
    host.call("saveWorkflowGraph", json!({"id": id, "baseRevision": 1, "graph": graph})).await;
    let run = host.call("startWorkflowRun", json!({"id": id, "requestId": "twice-1"})).await;
    let run_id = run["run"]["id"].as_str().unwrap();
    let waiting = wait_status(&host, run_id, "approval").await;
    let first = waiting["run"]["steps"].as_array().unwrap().iter().find(|s| s["nodeId"] == "a").unwrap()["id"].clone();
    host.call("decideWorkflowStep", json!({"stepId": first, "approved": true})).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !host.call("workflowRun", json!({"runId": run_id})).await["run"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["nodeId"] == "b" && s["status"] == "approval")
    {
        assert!(Instant::now() < deadline, "the second approval never came");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    host.call("decideWorkflowStep", json!({"stepId": first, "approved": false})).await;
    let after = host.call("workflowRun", json!({"runId": run_id})).await;
    assert_eq!(after["run"]["status"], "approval", "{after}");
}

#[tokio::test]
async fn a_step_run_on_its_own_is_picked_up_after_a_restart() {
    let mut host = common::host::Host::start().await;
    // The agent asks for a permission no one gives, then can't start again: the step is running when the host
    // stops and can only end once the host picks it up again.
    let agent = host.home.join("agent.py");
    std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_agent.py"), &agent).unwrap();
    let bot = host
        .call(
            "createBot",
            json!({"name": "Solo", "backend": "custom", "command": common::python_agent(&agent),
                "cwd": host.home.to_string_lossy(), "connectors": []}),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = host.call("createWorkflow", json!({"title": "Solo"})).await;
    let id = created["workflow"]["id"].as_str().unwrap();
    let graph = json!({
        "nodes": [{"id": "a", "kind": "agent", "at": {"x": 80, "y": 80}, "fields": {"botId": bot, "task": "go"}}],
        "edges": []
    });
    host.call("saveWorkflowGraph", json!({"id": id, "baseRevision": 1, "graph": graph})).await;
    let step = host.call("runWorkflowStep", json!({"id": id, "nodeId": "a", "requestId": "solo-1"})).await;
    let step_id = step["step"]["id"].clone();
    assert_eq!(step["step"]["status"], "running", "{step}");
    host.crash();
    host.restart(|home| std::fs::remove_file(home.join("agent.py")).unwrap()).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let read = host.call("workflowStep", json!({"stepId": step_id})).await;
        if read["step"]["status"] != "running" {
            break;
        }
        assert!(Instant::now() < deadline, "the step stayed running: {read}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let refused = host.refused("workflowStep", json!({"stepId": "missing"})).await;
    assert!(refused.contains("deleted"), "{refused}");
}

#[tokio::test]
async fn a_manual_run_starts_from_the_steps_when_there_is_no_trigger() {
    let host = common::host::Host::start().await;
    let created = host.call("createWorkflow", json!({"title": "Plain", "graph": {"nodes": [], "edges": []}})).await;
    let id = created["workflow"]["id"].as_str().unwrap();
    let graph = json!({
        "nodes": [
            {"id": "p", "kind": "prompt", "at": {"x": 80, "y": 80}, "fields": {"text": "hello"}},
            {"id": "o", "kind": "output", "at": {"x": 400, "y": 80}, "fields": {"target": "notify"}}
        ],
        "edges": [{"id": "p>o:text", "from": "p", "to": "o", "type": "text"}]
    });
    host.call("saveWorkflowGraph", json!({"id": id, "baseRevision": 1, "graph": graph})).await;
    let run = host.call("startWorkflowRun", json!({"id": id, "requestId": "plain-1"})).await;
    let done = wait_done(&host, run["run"]["id"].as_str().unwrap()).await;
    assert_eq!(done["run"]["status"], "done", "{done}");
    let output = done["run"]["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "output").unwrap();
    assert_eq!(output["status"], "done");
    assert_eq!(output["output"], "hello");
}

#[tokio::test]
async fn a_script_notifies_and_a_graph_save_cannot_add_a_step() {
    let host = common::host::Host::start().await;
    let script = "export const meta = { name: \"Ping\", description: \"\", phases: [{ title: \"Send\" }] }\nexport default async function ({ output, args, phase }) {\n  phase(\"Send\")\n  await output({ target: \"notify\", text: args.input })\n  return \"ok\"\n}\n";
    let created = host.call("createWorkflow", json!({"title": "Ping", "script": script})).await;
    let id = created["workflow"]["id"].as_str().unwrap();
    assert_eq!(created["workflow"]["source"], "script");
    assert_eq!(created["workflow"]["editMode"], "script");
    let run = host.call("startWorkflowRun", json!({"id": id, "requestId": "script-1", "input": "hello"})).await;
    let done = wait_done(&host, run["run"]["id"].as_str().unwrap()).await;
    assert_eq!(done["run"]["status"], "done", "{done}");
    assert_eq!(done["run"]["output"], "ok");
    let graph = created["workflow"]["graph"].clone();
    let mut nodes = graph["nodes"].as_array().unwrap().clone();
    nodes
        .push(json!({"id": "a", "kind": "agent", "at": {"x": 480, "y": 80}, "fields": {"botId": "bot", "task": "Hi"}}));
    let refused = host
        .refused(
            "saveWorkflowGraph",
            json!({"id": id, "baseRevision": created["workflow"]["revision"], "graph": {"nodes": nodes, "edges": []}}),
        )
        .await;
    assert!(refused.contains("This workflow is a script"), "{refused}");
}

async fn wait_done(host: &common::host::Host, run_id: &str) -> Value {
    wait_status(host, run_id, "done").await
}

async fn wait_status(host: &common::host::Host, run_id: &str, status: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let detail = host.call("workflowRun", json!({"runId": run_id})).await;
        if detail["run"]["status"] == status {
            return detail;
        }
        assert!(Instant::now() < deadline, "run stayed {}: {detail}", detail["run"]["status"]);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn chat_approval_handoff_and_paths_work_across_graph_and_script_runs() {
    let host = common::host::Host::start().await;
    let initiator = host.fixture_bot("Initiator", "mode_agent.py", "").await;
    let worker = host.fixture_bot("Worker", "mode_agent.py", "").await;

    // 1. Graph workflow: Agent -> Approval -> Agent -> Output, started with JSON-wrapped input + paths + initiatorBotId.
    let created = host.call("createWorkflow", json!({"title": "Graph E2E"})).await;
    let wf_id = created["workflow"]["id"].as_str().unwrap().to_owned();
    let graph = json!({
        "nodes": [
            {"id": "t", "kind": "trigger", "at": {"x": 80, "y": 80}, "fields": {"trigger": "manual"}},
            {"id": "a1", "kind": "agent", "at": {"x": 320, "y": 80}, "fields": {"botId": worker, "task": "Inspect files", "label": "Inspector"}},
            {"id": "ap", "kind": "approval", "at": {"x": 580, "y": 80}, "fields": {"question": "Proceed with fix?"}},
            {"id": "a2", "kind": "agent", "at": {"x": 840, "y": 80}, "fields": {"botId": worker, "task": "Finalize patch"}},
            {"id": "out", "kind": "output", "at": {"x": 1100, "y": 80}, "fields": {"target": "notify"}}
        ],
        "edges": [
            {"id": "t>a1:text", "from": "t", "to": "a1", "type": "text"},
            {"id": "a1>ap:text", "from": "a1", "to": "ap", "type": "text"},
            {"id": "ap>a2:text", "from": "ap", "to": "a2", "type": "text"},
            {"id": "a2>out:text", "from": "a2", "to": "out", "type": "text"}
        ]
    });
    host.call("saveWorkflowGraph", json!({"id": wf_id, "baseRevision": 1, "graph": graph})).await;

    let started = host
        .call(
            "startWorkflowRun",
            json!({
                "id": wf_id,
                "requestId": "graph-ctx-1",
                "initiatorBotId": initiator,
                "input": "{\"input\":\"Check auth bug\",\"paths\":[\"/repo/src/auth.rs\"],\"cwd\":\"/repo\"}"
            }),
        )
        .await;
    let run_id = started["run"]["id"].as_str().unwrap().to_owned();
    let waiting = wait_status(&host, &run_id, "approval").await;
    let ap_step_id = waiting["run"]["steps"].as_array().unwrap().iter().find(|s| s["nodeId"] == "ap").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Pending approval card is posted into the initiating bot chat.
    let history_pending = host.call("history", json!({"botId": initiator})).await;
    let card_pending = history_pending["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == format!("workflow-approval-{ap_step_id}"))
        .expect("pending approval card in initiator chat");
    assert_eq!(card_pending["data"]["workflowApproval"]["status"], "pending");
    assert_eq!(card_pending["data"]["workflowApproval"]["question"], "Proceed with fix?");

    host.call("decideWorkflowStep", json!({"stepId": ap_step_id, "approved": true})).await;
    let done = wait_done(&host, &run_id).await;
    let final_out = done["run"]["output"].as_str().unwrap_or("");
    assert!(final_out.contains("Finalize patch"), "graph output populated: {done}");
    assert!(final_out.contains("/repo/src/auth.rs"), "paths preserved after approval: {done}");
    assert!(final_out.contains("Check auth bug"), "initial payload preserved after approval: {done}");

    let history_done = host.call("history", json!({"botId": initiator})).await;
    let entries = history_done["entries"].as_array().unwrap();
    let card_settled = entries
        .iter()
        .find(|e| e["id"] == format!("workflow-approval-{ap_step_id}"))
        .expect("approval card settled in initiator chat");
    assert_eq!(card_settled["data"]["workflowApproval"]["status"], "approved");
    let handoff = entries
        .iter()
        .find(|e| e["id"] == format!("workflow-handoff-{run_id}"))
        .expect("handoff card posted to initiator chat");
    assert_eq!(handoff["data"]["workflowHandoff"]["status"], "done");
    assert!(handoff["data"]["workflowHandoff"]["output"].as_str().unwrap_or("").contains("Finalize patch"));
    let g_start = handoff["data"]["workflowHandoff"]["startedAt"].as_i64().expect("graph startedAt");
    let g_end = handoff["data"]["workflowHandoff"]["endedAt"].as_i64().expect("graph endedAt");
    assert!(g_start > 0 && g_end >= g_start);
    assert_eq!(handoff["data"]["workflowHandoff"]["durationMs"].as_i64(), Some(g_end - g_start));

    // 2. Script workflow owned by worker with object input + path, plus approval gate.
    let script = format!(
        "export const meta = {{ name: \"Script Ctx\", description: \"\" }}\nexport default async function ({{ agent, approval, args }}) {{\n  const first = await agent({}, \"Audit: \" + args.input, {{ label: \"Auditor\" }})\n  await approval(\"Ship script result?\")\n  return first\n}}\n",
        json!(worker)
    );
    let swf = host.call("createWorkflow", json!({"title": "Script Ctx", "script": script})).await;
    let swf_id = swf["workflow"]["id"].as_str().unwrap().to_owned();
    let srun = host
        .call(
            "startWorkflowRun",
            json!({
                "id": swf_id,
                "requestId": "script-ctx-1",
                "initiatorBotId": initiator,
                "input": {"repo": "/repo/app", "goal": "ship"},
                "paths": ["/repo/app/Cargo.toml"]
            }),
        )
        .await;
    let srun_id = srun["run"]["id"].as_str().unwrap().to_owned();
    let swait = wait_status_within(&host, &srun_id, "approval", Duration::from_secs(20)).await;
    let sap_id = swait["run"]["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "approval").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    host.call("decideWorkflowStep", json!({"stepId": sap_id, "approved": true})).await;
    let sdone = wait_status_within(&host, &srun_id, "done", Duration::from_secs(20)).await;
    let sout = sdone["run"]["output"].as_str().unwrap_or("");
    assert!(sout.contains("/repo/app/Cargo.toml"), "script preserves Target paths: {sdone}");
    assert!(sout.contains("ship"), "script preserves object input: {sdone}");

    let shistory = host.call("history", json!({"botId": initiator})).await;
    let shandoff = shistory["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == format!("workflow-handoff-{srun_id}"))
        .expect("script handoff card in initiator chat");
    assert_eq!(shandoff["data"]["workflowHandoff"]["status"], "done");
    let s_start = shandoff["data"]["workflowHandoff"]["startedAt"].as_i64().expect("script startedAt");
    let s_end = shandoff["data"]["workflowHandoff"]["endedAt"].as_i64().expect("script endedAt");
    assert!(s_start > 0 && s_end >= s_start);
    assert_eq!(shandoff["data"]["workflowHandoff"]["durationMs"].as_i64(), Some(s_end - s_start));
}

async fn wait_status_within(host: &common::host::Host, run_id: &str, status: &str, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let detail = host.call("workflowRun", json!({"runId": run_id})).await;
        if detail["run"]["status"] == status {
            return detail;
        }
        assert!(Instant::now() < deadline, "run stayed {}: {detail}", detail["run"]["status"]);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
