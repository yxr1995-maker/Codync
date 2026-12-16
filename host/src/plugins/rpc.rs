//! Newline-delimited JSON-RPC 2.0 client over plugin child `stdin` / `stdout` with bounded `stderr` logging.
//!
//! Host→plugin requests (hooks, ping, shutdown) and plugin→host requests (e.g. `host/chat.oneshot`) share the
//! same framing; responses demux by numeric `id`.

use crate::LockExt as _;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{Notify, mpsc, oneshot, watch};

const MAX_STDOUT_LINE_BYTES: usize = 1024 * 1024;
const MAX_STDERR_LINE_BYTES: usize = 4096;
const WRITER_QUEUE_CAP: usize = 128;

/// Plugin→host JSON-RPC handler. Returns `Ok(result)` or `Err((code, message))`.
pub type HostRequestFuture = Pin<Box<dyn Future<Output = std::result::Result<Value, (i64, String)>> + Send>>;
pub type HostRequestHandler = Arc<dyn Fn(String, Value) -> HostRequestFuture + Send + Sync>;

#[derive(Clone)]
pub struct RpcClient {
    inner: Arc<RpcInner>,
}

struct RpcInner {
    plugin_id: String,
    next_id: AtomicU64,
    tx: mpsc::Sender<String>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>,
    inflight: AtomicUsize,
    inflight_done: Notify,
    closed: AtomicBool,
    closed_tx: watch::Sender<bool>,
    host_handler: Option<HostRequestHandler>,
}

struct InflightGuard<'a>(&'a RpcInner);

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        if self.0.inflight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.inflight_done.notify_waiters();
        }
    }
}

impl RpcClient {
    /// Spawns background writer, `stdout` demuxer (responses + optional host requests), and `stderr` logger.
    pub fn spawn(
        plugin_id: String,
        stdin: ChildStdin,
        stdout: ChildStdout,
        stderr: ChildStderr,
        host_handler: Option<HostRequestHandler>,
    ) -> Self {
        let (tx, rx) = mpsc::channel(WRITER_QUEUE_CAP);
        let (closed_tx, _) = watch::channel(false);
        let inner = Arc::new(RpcInner {
            plugin_id,
            next_id: AtomicU64::new(1),
            tx,
            pending: Mutex::new(HashMap::new()),
            inflight: AtomicUsize::new(0),
            inflight_done: Notify::new(),
            closed: AtomicBool::new(false),
            closed_tx,
            host_handler,
        });

        tokio::spawn(writer_task(Arc::clone(&inner), stdin, rx));
        tokio::spawn(stdout_task(Arc::clone(&inner), stdout));
        tokio::spawn(stderr_task(inner.plugin_id.clone(), stderr));

        Self { inner }
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Sends a JSON-RPC 2.0 request and awaits the matching `id` response up to `timeout`.
    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        if self.is_closed() {
            bail!("plugin rpc connection is closed");
        }
        self.inner.inflight.fetch_add(1, Ordering::SeqCst);
        let _guard = InflightGuard(&self.inner);

        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');

        let (resp_tx, resp_rx) = oneshot::channel();
        self.inner.pending.locked().insert(id, resp_tx);

        if self.inner.tx.send(line).await.is_err() {
            self.inner.pending.locked().remove(&id);
            bail!("plugin rpc stdin writer closed");
        }

        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                self.inner.pending.locked().remove(&id);
                bail!("plugin rpc response channel closed")
            }
            Err(_) => {
                self.inner.pending.locked().remove(&id);
                bail!("plugin rpc `{method}` timed out after {}ms", timeout.as_millis())
            }
        }
    }

    /// Waits for active requests to settle up to `timeout`.
    pub async fn wait_inflight(&self, timeout: Duration) {
        if self.inner.inflight.load(Ordering::SeqCst) == 0 {
            return;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        while self.inner.inflight.load(Ordering::SeqCst) > 0 {
            let notified = self.inner.inflight_done.notified();
            if self.inner.inflight.load(Ordering::SeqCst) == 0 {
                break;
            }
            let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
                break;
            };
            if tokio::time::timeout(remaining, notified).await.is_err() {
                break;
            }
        }
    }
}

fn mark_closed(inner: &RpcInner, reason: &str) {
    if !inner.closed.swap(true, Ordering::SeqCst) {
        let _ = inner.closed_tx.send(true);
    }
    let pending: Vec<_> = inner.pending.locked().drain().collect();
    for (_, tx) in pending {
        let _ = tx.send(Err(anyhow!("{reason}")));
    }
}

async fn writer_task(inner: Arc<RpcInner>, mut stdin: ChildStdin, mut rx: mpsc::Receiver<String>) {
    while let Some(line) = rx.recv().await {
        if let Err(err) = stdin.write_all(line.as_bytes()).await {
            tracing::debug!(plugin = %inner.plugin_id, %err, "plugin rpc stdin write failed");
            mark_closed(&inner, "plugin stdin write failed");
            return;
        }
        if let Err(err) = stdin.flush().await {
            tracing::debug!(plugin = %inner.plugin_id, %err, "plugin rpc stdin flush failed");
            mark_closed(&inner, "plugin stdin flush failed");
            return;
        }
    }
}

async fn stdout_task(inner: Arc<RpcInner>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    loop {
        match read_line_bounded(&mut reader, MAX_STDOUT_LINE_BYTES).await {
            Ok(Some((line, truncated))) => {
                if truncated {
                    tracing::warn!(plugin = %inner.plugin_id, "plugin rpc stdout line exceeded limit");
                    continue;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                    tracing::warn!(plugin = %inner.plugin_id, "ignored malformed json-rpc frame on stdout");
                    continue;
                };
                // Plugin→host request: has `method` (+ optional `id`).
                if let Some(method) = value.get("method").and_then(Value::as_str) {
                    let req_id = value.get("id").cloned();
                    let params = value.get("params").cloned().unwrap_or(Value::Null);
                    if inner.host_handler.is_none() {
                        if let Some(ref id) = req_id {
                            enqueue_host_error(&inner, id, -32601, &format!("Method not found: {method}"));
                        }
                        continue;
                    }
                    dispatch_host_request(Arc::clone(&inner), method.to_owned(), params, req_id);
                    continue;
                }
                let Some(id) = value.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                let Some(tx) = inner.pending.locked().remove(&id) else {
                    tracing::debug!(plugin = %inner.plugin_id, id, "ignored unmatched rpc response");
                    continue;
                };
                let reply = if let Some(err) = value.get("error").filter(|v| !v.is_null()) {
                    let msg = err.get("message").and_then(Value::as_str).unwrap_or("plugin rpc error");
                    Err(anyhow!("{msg}"))
                } else {
                    Ok(value.get("result").cloned().unwrap_or(Value::Null))
                };
                let _ = tx.send(reply);
            }
            Ok(None) => {
                mark_closed(&inner, "plugin stdout closed");
                return;
            }
            Err(err) => {
                tracing::debug!(plugin = %inner.plugin_id, %err, "plugin rpc stdout read error");
                mark_closed(&inner, "plugin stdout read error");
                return;
            }
        }
    }
}

fn dispatch_host_request(inner: Arc<RpcInner>, method: String, params: Value, req_id: Option<Value>) {
    let Some(handler) = inner.host_handler.clone() else {
        if let Some(ref id) = req_id {
            enqueue_host_error(&inner, id, -32601, &format!("Method not found: {method}"));
        }
        return;
    };
    tokio::spawn(async move {
        let outcome = handler(method.clone(), params).await;
        let Some(id) = req_id else {
            return;
        };
        let payload = match outcome {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": code, "message": message},
            }),
        };
        let mut line = match serde_json::to_string(&payload) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(plugin = %inner.plugin_id, %err, "failed serializing host rpc response");
                return;
            }
        };
        line.push('\n');
        if inner.tx.send(line).await.is_err() {
            tracing::debug!(plugin = %inner.plugin_id, "plugin rpc stdin closed while answering host request");
        }
    });
}

fn enqueue_host_error(inner: &RpcInner, id: &Value, code: i64, message: &str) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message},
    });
    let Ok(mut line) = serde_json::to_string(&payload) else {
        return;
    };
    line.push('\n');
    let tx = inner.tx.clone();
    tokio::spawn(async move {
        let _ = tx.send(line).await;
    });
}

async fn stderr_task(plugin_id: String, stderr: ChildStderr) {
    let mut reader = BufReader::new(stderr);
    loop {
        match read_line_bounded(&mut reader, MAX_STDERR_LINE_BYTES).await {
            Ok(Some((line, truncated))) => {
                let text = line.trim_end_matches(['\r', '\n']);
                if !text.is_empty() {
                    tracing::warn!(plugin = %plugin_id, truncated, line = %text, "plugin stderr");
                }
            }
            Ok(None) => return,
            Err(err) => {
                tracing::debug!(plugin = %plugin_id, %err, "plugin stderr read stopped");
                return;
            }
        }
    }
}

async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<(String, bool)>> {
    let mut buf = Vec::new();
    let mut truncated = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            let s = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some((s, truncated)));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            let room = max_bytes.saturating_sub(buf.len());
            if take <= room {
                buf.extend_from_slice(&available[..take]);
            } else {
                buf.extend_from_slice(&available[..room]);
                truncated = true;
            }
            reader.consume(take);
            let s = String::from_utf8_lossy(&buf).into_owned();
            return Ok(Some((s, truncated)));
        }
        let len = available.len();
        let room = max_bytes.saturating_sub(buf.len());
        if len <= room {
            buf.extend_from_slice(available);
        } else {
            buf.extend_from_slice(&available[..room]);
            truncated = true;
        }
        reader.consume(len);
    }
}

#[allow(dead_code, reason = "helper used by unit tests and callers checking framing")]
pub(crate) fn _rpc_error_context(err: anyhow::Error) -> anyhow::Error {
    err.context("json-rpc call")
}
