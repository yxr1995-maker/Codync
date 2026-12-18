//! `codync-host mcp local`: a local connector's command, started with the keys the host gives it, so they never sit
//! in the agent's MCP config, and relayed on stdio. When it can't start, or ends before it answers anything (`docker`
//! with its daemon stopped, #713), the chat hears why (`connectorFailed`) and this answers in its place as a server
//! with no tools: an agent that stops every turn for one server that failed (Antigravity) goes on without it.

use super::stderr;
use crate::market::health::{self, State};
use crate::market::unavailable::Stage;
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines, Stdin, Stdout};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;

/// The agent's side of the connection: its messages, one per line.
type AgentLines = Lines<BufReader<Stdin>>;

/// How long the host may take to give the command and keys: it first checks the registry for a newer version (15 s)
/// and reads each saved 1Password value (up to 20 s each).
const RUNTIME_WAIT: Duration = Duration::from_mins(3);

/// How long a command whose stdout closed may take to end before it's stopped: it can't answer any more.
const EXIT_WAIT: Duration = Duration::from_secs(2);

/// Maximum size of a single child stdout JSON-RPC line inspected for auth health classification.
const MAX_INSPECT_LINE: usize = 64 * 1024;

struct LocalHealth {
    port: u16,
    token: String,
    connector: String,
    bot: Option<String>,
    revision: String,
    epoch: Option<u64>,
    state: Option<State>,
    has_saved_credentials: bool,
    notified_rejected: bool,
}

impl LocalHealth {
    fn from_runtime(port: u16, token: String, connector: String, bot: Option<String>, runtime: &Value) -> Self {
        let state = serde_json::from_value(runtime["health"].clone()).ok();
        let revision = runtime["authRevision"].as_str().unwrap_or_default().to_owned();
        let epoch = runtime["healthEpoch"].as_u64();
        let has_saved_credentials = runtime["env"].as_object().is_some_and(|env| !env.is_empty());
        Self { port, token, connector, bot, revision, epoch, state, has_saved_credentials, notified_rejected: false }
    }

    async fn report(&mut self, state: State, status: Option<u16>) {
        if state == State::Rejected && !self.has_saved_credentials {
            return;
        }
        let same_state = self.state.unwrap_or(State::Ok) == state;
        let notify_chat = state == State::Rejected && self.bot.is_some() && !self.notified_rejected;
        if same_state && !notify_chat {
            return;
        }
        self.state = Some(state);
        if state == State::Rejected && self.bot.is_some() {
            self.notified_rejected = true;
        } else if state == State::Ok {
            self.notified_rejected = false;
        }
        let mut body = json!({
            "id": self.connector,
            "authRevision": self.revision,
            "epoch": self.epoch,
            "state": state,
            "status": status,
        });
        if let Some(bot) = &self.bot {
            body["botId"] = json!(bot);
        }
        let sent = crate::local_http()
            .post(format!("http://127.0.0.1:{}/api/connectorHealth", self.port))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_secs(10))
            .send()
            .await;
        if let Err(e) = sent {
            eprintln!("couldn't tell the Codync host how the local connector answered: {e}");
        }
    }
}

/// How a started command's relay ended.
enum Relayed {
    /// It ended after it answered, or after the agent left.
    Ended(ExitStatus),
    /// It ended without answering the agent, which is still there: why, and the agent's messages it left unanswered.
    Silent { why: String, unanswered: Vec<String>, stderr_tail: String },
}

/// Runs connector `connector` for `bot`'s chat on stdio until the agent closes it.
pub async fn serve_local(connector: String, bot: Option<String>, port: u16) -> Result<()> {
    let token = tokio::task::spawn_blocking(super::local_token).await.unwrap_or_default();
    let token = token.trim();
    let mut agent = BufReader::new(tokio::io::stdin()).lines();
    let (stage, error, unanswered, rejected) = match start(&connector, token, port, bot.clone()).await {
        Ok((child, mut health)) => match relay(child, &mut agent, &mut health).await? {
            Relayed::Ended(status) => exit(&connector, status),
            Relayed::Silent { why, unanswered, stderr_tail } => {
                if health.has_saved_credentials
                    && let Some(rejection) = health::classify_auth_rejection_text(&stderr_tail)
                {
                    health.report(State::Rejected, rejection.status).await;
                    (Stage::Exited, "The server refused the saved credential.".to_owned(), unanswered, true)
                } else {
                    (Stage::Exited, why, unanswered, false)
                }
            }
        },
        Err((stage, error)) => (stage, error, Vec::new(), false),
    };
    tracing::warn!(connector, ?stage, error, "a connector isn't running; serving it with no tools");
    if !rejected && let Some(bot) = &bot {
        let body = json!({"botId": bot, "id": connector, "stage": stage, "error": error});
        if let Err(error) = super::host_call(port, token, "connectorFailed", &body, Duration::from_secs(10)).await {
            tracing::warn!(error = format!("{error:#}"), "couldn't tell the host a connector isn't running");
        }
    }
    serve_empty(&connector, &error, unanswered, agent).await
}

/// Ends this process as the command ended. Not by returning: `tokio::io::stdin` reads on a blocking thread the
/// runtime waits for on shutdown, so with the agent still there this would look alive until its next message.
fn exit(connector: &str, status: ExitStatus) -> ! {
    if status.success() {
        std::process::exit(0);
    }
    tracing::warn!(connector, %status, "a connector's command ended unsuccessfully");
    std::process::exit(1)
}

/// The connector's command, started with its keys; why not when it can't be.
async fn start(
    connector: &str,
    token: &str,
    port: u16,
    bot: Option<String>,
) -> Result<(Child, LocalHealth), (Stage, String)> {
    let credentials = |e: &dyn std::fmt::Display| (Stage::Credentials, format!("its keys couldn't be read: {e}"));
    let res = super::host_call(port, token, "connectorRuntime", &json!({"id": connector}), RUNTIME_WAIT)
        .await
        .map_err(|e| credentials(&e))?;
    if !res.status().is_success() {
        return Err(credentials(&res.status()));
    }
    let v: Value = res.json().await.map_err(|e| credentials(&e))?;
    let health = LocalHealth::from_runtime(port, token.to_owned(), connector.to_owned(), bot, &v);
    let command = v["command"].as_str().ok_or((Stage::Start, "it isn't a local connector".to_owned()))?;
    let mut child = tokio::process::Command::new(codync_agent::shell::program(command));
    child.args(v["args"].as_array().into_iter().flatten().filter_map(Value::as_str));
    for (k, v) in v["env"].as_object().into_iter().flatten() {
        if let Some(v) = v.as_str() {
            child.env(k, v);
        }
    }
    let child = child
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| (Stage::Start, format!("couldn't start {command}: {e}")))?;
    Ok((child, health))
}

fn classify_rpc_outcome(msg: &Value, method: Option<&str>) -> Option<(State, Option<u16>)> {
    if let Some(rejection) = health::classify_rpc_auth_rejection(msg) {
        return Some((State::Rejected, rejection.status));
    }
    if msg.get("error").is_none()
        && msg.get("result").is_some()
        && msg["result"]["isError"] != true
        && matches!(method, Some("tools/call" | "resources/read" | "prompts/get"))
    {
        return Some((State::Ok, None));
    }
    None
}

async fn inspect_child_line(line: &[u8], pending_methods: &mut HashMap<String, String>, health: &mut LocalHealth) {
    let Ok(msg) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    if msg.get("method").is_some() {
        return;
    }
    let Some(id) = msg.get("id").filter(|id| !id.is_null()) else {
        return;
    };
    let method = pending_methods.remove(&id.to_string());
    if let Some((state, status)) = classify_rpc_outcome(&msg, method.as_deref()) {
        health.report(state, status).await;
    }
}

/// Relays the agent's messages to `child` and its answers back until it ends. The agent's messages are kept until the
/// command first answers, so one that ends before that can be answered in its place.
async fn relay(mut child: Child, agent: &mut AgentLines, health: &mut LocalHealth) -> Result<Relayed> {
    let mut from_child = child.stdout.take().expect("the command's stdout is piped");
    let err = tokio::spawn(stderr::tail(child.stderr.take().expect("the command's stderr is piped"), false));
    let (to_child, lines) = mpsc::unbounded_channel();
    tokio::spawn(feed(child.stdin.take().expect("the command's stdin is piped"), lines));
    let mut to_child = Some(to_child);
    let mut out = tokio::io::stdout();
    let mut unanswered = Some(Vec::new());
    let mut pending_methods = HashMap::new();
    let mut inspect_buf = Vec::new();
    let mut drop_until_newline = false;
    let mut buf = vec![0; 64 * 1024];
    loop {
        tokio::select! {
            line = agent.next_line(), if to_child.is_some() => match line? {
                Some(line) => {
                    if let Ok(msg) = serde_json::from_str::<Value>(&line)
                        && let Some(id) = msg.get("id").filter(|id| !id.is_null())
                        && let Some(method) = msg["method"].as_str()
                    {
                        if pending_methods.len() > 256 {
                            pending_methods.clear();
                        }
                        pending_methods.insert(id.to_string(), method.to_owned());
                    }
                    if let Some(kept) = &mut unanswered {
                        kept.push(line.clone());
                    }
                    // Fails only once the command stopped reading, which `feed` logged.
                    let _ = to_child.as_ref().expect("read only while the agent is there").send(line);
                }
                // The agent left: `feed` ends and closes the command's stdin, which ends it.
                None => to_child = None,
            },
            read = from_child.read(&mut buf) => {
                let n = read?;
                if n == 0 {
                    break;
                }
                unanswered = None;
                out.write_all(&buf[..n]).await?;
                out.flush().await?;
                for &byte in &buf[..n] {
                    if byte == b'\n' {
                        if drop_until_newline {
                            drop_until_newline = false;
                        } else if !inspect_buf.is_empty() {
                            inspect_child_line(&inspect_buf, &mut pending_methods, health).await;
                            inspect_buf.clear();
                        }
                    } else if !drop_until_newline {
                        if inspect_buf.len() >= MAX_INSPECT_LINE {
                            inspect_buf.clear();
                            drop_until_newline = true;
                        } else {
                            inspect_buf.push(byte);
                        }
                    }
                }
            }
        }
    }
    if !drop_until_newline && !inspect_buf.is_empty() {
        inspect_child_line(&inspect_buf, &mut pending_methods, health).await;
    }
    let status = if let Ok(status) = tokio::time::timeout(EXIT_WAIT, child.wait()).await {
        status?
    } else {
        child.start_kill()?;
        child.wait().await?
    };
    Ok(match unanswered {
        Some(unanswered) if to_child.is_some() => {
            let stderr_tail = stderr::finish(err).await;
            let why = stderr::reason(format!("it ended before it answered ({status})"), &stderr_tail);
            Relayed::Silent { why, unanswered, stderr_tail }
        }
        _ => Relayed::Ended(status),
    })
}

/// Writes the agent's `lines` to the command's stdin until the agent leaves or the command stops reading, apart from
/// the relay's reading: a command busy writing a large answer before it reads again is still read.
async fn feed(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<String>) {
    while let Some(line) = lines.recv().await {
        if let Err(error) = write_line(&mut stdin, line.as_bytes()).await {
            tracing::debug!(error = format!("{error:#}"), "a connector's command stopped reading");
            return;
        }
    }
}

async fn write_line(to: &mut (impl tokio::io::AsyncWrite + Unpin), line: &[u8]) -> std::io::Result<()> {
    to.write_all(line).await?;
    to.write_all(b"\n").await?;
    to.flush().await
}

/// An MCP server with no tools, telling why in its instructions: it answers `unanswered`, then the agent's messages
/// until it closes stdin.
async fn serve_empty(connector: &str, why: &str, unanswered: Vec<String>, mut agent: AgentLines) -> Result<()> {
    let mut out = tokio::io::stdout();
    for line in unanswered {
        reply(&mut out, &line, connector, why).await?;
    }
    while let Some(line) = agent.next_line().await? {
        reply(&mut out, &line, connector, why).await?;
    }
    Ok(())
}

/// Answers the agent's message `line` when it's a request.
async fn reply(out: &mut Stdout, line: &str, connector: &str, why: &str) -> Result<()> {
    let Ok(msg) = serde_json::from_str::<Value>(line) else { return Ok(()) };
    if let Some(reply) = answer(&msg, connector, why) {
        write_line(out, &serde_json::to_vec(&reply)?).await?;
    }
    Ok(())
}

/// The reply to `msg` from a connector that isn't running; none for a notification.
fn answer(msg: &Value, connector: &str, why: &str) -> Option<Value> {
    let id = msg.get("id").filter(|id| !id.is_null())?;
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(super::PROTOCOL_VERSION),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": connector, "version": env!("CARGO_PKG_VERSION")},
            "instructions": format!("This connector isn't running, so it has no tools in this chat: {why}"),
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": []}),
        method => {
            let error = json!({"code": -32601, "message": format!("unknown method {method}")});
            return Some(json!({"jsonrpc": "2.0", "id": id, "error": error}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;

    #[test]
    fn a_connector_that_didnt_start_answers_with_no_tools() {
        let why = "couldn't start docker: No such file or directory (os error 2)";
        let init =
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}});
        let reply = answer(&init, "github", why).expect("a request is answered");
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(reply["result"]["serverInfo"]["name"], "github");
        assert!(reply["result"]["instructions"].as_str().unwrap().contains(why));
        let list = answer(&json!({"id": 1, "method": "tools/list"}), "github", why).unwrap();
        assert_eq!(list["result"]["tools"], json!([]));
        assert_eq!(answer(&json!({"id": "p", "method": "ping"}), "github", why).unwrap()["result"], json!({}));
        let call = answer(&json!({"id": 2, "method": "tools/call", "params": {"name": "x"}}), "github", why).unwrap();
        assert_eq!(call["error"]["code"], -32601);
        assert!(answer(&json!({"method": "notifications/initialized"}), "github", why).is_none());
    }

    #[tokio::test]
    async fn local_health_reports_rpc_auth_rejection_and_clears_on_ok() {
        use axum::{Json, Router, routing};
        use std::sync::{Arc, Mutex};

        let reports = Arc::new(Mutex::new(Vec::<Value>::new()));
        let heard = reports.clone();
        let app = Router::new().route(
            "/api/connectorHealth",
            routing::post(move |Json(body): Json<Value>| async move {
                heard.locked().push(body);
                Json(json!({}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut health = LocalHealth::from_runtime(
            address.port(),
            "tok".into(),
            "local-gh".into(),
            Some("bot-a".into()),
            &json!({"authRevision": "r1", "healthEpoch": 2, "health": null, "env": {"GITHUB_TOKEN": "tok"}}),
        );
        let mut pending = HashMap::from([
            ("1".into(), "tools/list".into()),
            ("2".into(), "tools/call".into()),
            ("3".into(), "tools/call".into()),
            ("4".into(), "tools/call".into()),
            ("5".into(), "tools/list".into()),
            ("6".into(), "tools/call".into()),
            ("7".into(), "tools/call".into()),
        ]);

        // tools/list success does nothing when healthy.
        inspect_child_line(br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#, &mut pending, &mut health).await;
        assert!(reports.locked().is_empty());

        // Ordinary parameter error (-32602) never triggers Rejected.
        inspect_child_line(
            br#"{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"Invalid params: unauthorized param"}}"#,
            &mut pending,
            &mut health,
        )
        .await;
        assert!(reports.locked().is_empty());

        // Explicit 401 in tool result reports Rejected once with botId and no raw error text.
        inspect_child_line(
            br#"{"jsonrpc":"2.0","id":3,"result":{"isError":true,"content":[{"type":"text","text":"HTTP 401 Unauthorized: private-token-leak"}]}}"#,
            &mut pending,
            &mut health,
        )
        .await;
        inspect_child_line(
            br#"{"jsonrpc":"2.0","id":4,"result":{"isError":true,"content":[{"type":"text","text":"HTTP 401 Unauthorized"}]}}"#,
            &mut pending,
            &mut health,
        )
        .await;
        assert_eq!(
            *reports.locked(),
            vec![
                json!({"id": "local-gh", "authRevision": "r1", "epoch": 2, "state": "rejected", "status": 401, "botId": "bot-a"})
            ]
        );
        assert!(!reports.locked()[0].to_string().contains("private-token-leak"));

        // Static tools/list must NOT clear Rejected.
        inspect_child_line(br#"{"jsonrpc":"2.0","id":5,"result":{"tools":[]}}"#, &mut pending, &mut health).await;
        assert_eq!(reports.locked().len(), 1);

        // Server-initiated RPC request reusing id 6 must NOT clear Rejected or remove pending entry.
        inspect_child_line(br#"{"jsonrpc":"2.0","id":6,"method":"roots/list","params":{}}"#, &mut pending, &mut health)
            .await;
        assert_eq!(reports.locked().len(), 1);
        assert_eq!(pending.get("6").map(String::as_str), Some("tools/call"));

        // Response missing both error and result must NOT clear Rejected.
        inspect_child_line(br#"{"jsonrpc":"2.0","id":7}"#, &mut pending, &mut health).await;
        assert_eq!(reports.locked().len(), 1);

        // A real operational call succeeding clears Rejected back to Ok.
        inspect_child_line(br#"{"jsonrpc":"2.0","id":6,"result":{"content":[]}}"#, &mut pending, &mut health).await;
        assert_eq!(
            reports.locked().last().unwrap(),
            &json!({"id": "local-gh", "authRevision": "r1", "epoch": 2, "state": "ok", "status": null, "botId": "bot-a"})
        );

        assert_eq!(
            health::classify_auth_rejection_text("Error: HTTP 403 Forbidden"),
            Some(health::AuthRejection { status: Some(403) })
        );
        assert_eq!(health::classify_auth_rejection_text("Cannot connect to Docker daemon"), None);

        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn local_health_ignores_rejection_without_saved_env() {
        use axum::{Json, Router, routing};
        use std::sync::{Arc, Mutex};

        let reports = Arc::new(Mutex::new(Vec::<Value>::new()));
        let heard = reports.clone();
        let app = Router::new().route(
            "/api/connectorHealth",
            routing::post(move |Json(body): Json<Value>| async move {
                heard.locked().push(body);
                Json(json!({}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut health = LocalHealth::from_runtime(
            address.port(),
            "tok".into(),
            "local-no-env".into(),
            Some("bot-a".into()),
            &json!({"authRevision": "r1", "healthEpoch": 0, "health": null, "env": {}}),
        );
        assert!(!health.has_saved_credentials);
        let mut pending = HashMap::from([("1".into(), "tools/call".into())]);
        inspect_child_line(
            br#"{"jsonrpc":"2.0","id":1,"result":{"isError":true,"content":[{"type":"text","text":"HTTP 401 Unauthorized"}]}}"#,
            &mut pending,
            &mut health,
        )
        .await;
        assert!(reports.locked().is_empty());

        server.abort();
        let _ = server.await;
    }
}
