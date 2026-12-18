//! Chrome `DevTools` Protocol (CDP) loopback WebSocket client, Fetch SSRF guard, and paced screencast streaming.

use super::lock::BrowserLockTable;
use super::policy::{self, DnsResolver, PolicyContext, sanitize_url_for_log};
use super::{BrowserError, BrowserInputEvent, MouseKind, NavAction, Viewport};
use crate::LockExt as _;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use futures::{SinkExt as _, StreamExt as _};
use image::ImageFormat;
use image::codecs::jpeg::JpegEncoder;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

pub const SCREENCAST_QUALITY: u32 = 70;
pub const MAX_FRAME_BYTES: usize = 180 * 1024;
const MAX_RAW_BASE64_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRACKED_NETWORK_ENDPOINTS: usize = 512;
pub const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(125);
const CDP_CMD_TIMEOUT: Duration = Duration::from_secs(15);

/// Callback returning the current `PolicyContext` (including live devServer ports and all active CDP ports).
pub type PolicyContextFn = Arc<dyn Fn() -> PolicyContext + Send + Sync>;

/// Metadata snapshot of the active browser page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageMeta {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

impl PageMeta {
    pub fn to_event(&self, lock_state: &str) -> Value {
        json!({
            "type": "meta",
            "url": self.url,
            "title": self.title,
            "loading": self.loading,
            "canGoBack": self.can_go_back,
            "canGoForward": self.can_go_forward,
            "state": lock_state,
        })
    }
}

#[derive(Clone, Debug)]
struct BufferedFrame {
    data: String,
    w: u32,
    h: u32,
    ts: u64,
}

struct EmittedFrame {
    seq: u64,
    event: Value,
    raw: BufferedFrame,
}

#[derive(Default)]
struct FramePacer {
    streaming: bool,
    next_seq: u64,
    in_flight_seq: Option<u64>,
    last_sent_at: Option<Instant>,
    pending: Option<BufferedFrame>,
}

impl FramePacer {
    fn start(&mut self) {
        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        self.streaming = true;
        self.in_flight_seq = None;
        self.pending = None;
    }

    fn stop(&mut self) {
        self.streaming = false;
        self.in_flight_seq = None;
        self.pending = None;
    }

    fn push_frame(&mut self, frame: BufferedFrame, now: Instant) -> Option<EmittedFrame> {
        if !self.streaming {
            return None;
        }
        let interval_elapsed = self.last_sent_at.is_none_or(|prev| now.duration_since(prev) >= MIN_FRAME_INTERVAL);
        if self.in_flight_seq.is_none() && interval_elapsed {
            return Some(self.take_for_emit(frame, now));
        }
        // Only keep the latest intermediate frame while backpressured or interval-capped.
        self.pending = Some(frame);
        None
    }

    fn ack(&mut self, seq: u64, now: Instant) -> (bool, Option<EmittedFrame>) {
        if self.in_flight_seq != Some(seq) {
            return (false, None);
        }
        self.in_flight_seq = None;
        let ready = self.try_flush_pending(now);
        (true, ready)
    }

    fn try_flush_pending(&mut self, now: Instant) -> Option<EmittedFrame> {
        if !self.streaming || self.in_flight_seq.is_some() {
            return None;
        }
        let interval_elapsed = self.last_sent_at.is_none_or(|prev| now.duration_since(prev) >= MIN_FRAME_INTERVAL);
        if !interval_elapsed {
            return None;
        }
        let frame = self.pending.take()?;
        Some(self.take_for_emit(frame, now))
    }

    /// Reverts `in_flight_seq` when `try_send` hits a full subscriber queue so ack backpressure does not deadlock.
    /// Intentionally keeps `last_sent_at` so `pacer_task` waits `MIN_FRAME_INTERVAL` before retrying.
    fn rollback_emit(&mut self, seq: u64, frame: BufferedFrame) {
        if self.in_flight_seq == Some(seq) {
            self.in_flight_seq = None;
            if self.streaming && self.pending.is_none() {
                self.pending = Some(frame);
            }
        }
    }

    fn next_flush_delay(&self, now: Instant) -> Option<Duration> {
        if !self.streaming || self.in_flight_seq.is_some() || self.pending.is_none() {
            return None;
        }
        let Some(prev) = self.last_sent_at else {
            return Some(Duration::ZERO);
        };
        Some(MIN_FRAME_INTERVAL.saturating_sub(now.duration_since(prev)))
    }

    fn take_for_emit(&mut self, frame: BufferedFrame, now: Instant) -> EmittedFrame {
        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.in_flight_seq = Some(seq);
        self.last_sent_at = Some(now);
        let event = json!({
            "type": "frame",
            "seq": seq,
            "mime": "image/jpeg",
            "data": frame.data,
            "w": frame.w,
            "h": frame.h,
            "ts": frame.ts,
        });
        EmittedFrame { seq, event, raw: frame }
    }
}

struct ActiveSubscriber {
    id: u64,
    tx: mpsc::Sender<Value>,
}

struct StreamShared {
    meta: PageMeta,
    viewport: Viewport,
    pacer: FramePacer,
    next_subscriber_id: u64,
    subscriber: Option<ActiveSubscriber>,
    pacer_wake: Arc<Notify>,
}

type PendingReply = oneshot::Sender<Result<Value, BrowserError>>;

/// Live CDP connection to one Chromium instance on loopback.
pub struct CdpClient {
    bot_id: String,
    cdp_port: u16,
    page_session_id: OnceLock<String>,
    main_frame_id: Mutex<Option<String>>,
    next_id: AtomicU64,
    out_tx: mpsc::Sender<String>,
    pending: Arc<Mutex<HashMap<u64, PendingReply>>>,
    network_endpoints: Mutex<HashMap<String, (IpAddr, u16)>>,
    shared: Arc<Mutex<StreamShared>>,
    locks: Arc<BrowserLockTable>,
    policy_ctx: PolicyContextFn,
    resolver: Arc<dyn DnsResolver>,
    closed: Arc<AtomicBool>,
    io_task: Mutex<Option<JoinHandle<()>>>,
    event_task: Mutex<Option<JoinHandle<()>>>,
    pacer_task: Mutex<Option<JoinHandle<()>>>,
}

impl CdpClient {
    /// Connects to a Chromium browser WebSocket endpoint on loopback (`127.0.0.1`), attaches to a page target,
    /// enables `Page` & `Fetch` SSRF interception, and applies the initial viewport.
    pub async fn connect(
        bot_id: String,
        cdp_port: u16,
        ws_path: &str,
        viewport: Viewport,
        locks: Arc<BrowserLockTable>,
        policy_ctx: PolicyContextFn,
        resolver: Arc<dyn DnsResolver>,
    ) -> Result<Arc<Self>, BrowserError> {
        let normalized_path = if ws_path.starts_with('/') { ws_path.to_owned() } else { format!("/{ws_path}") };
        let url = format!("ws://127.0.0.1:{cdp_port}{normalized_path}");
        let (ws, _) = tokio::time::timeout(CDP_CMD_TIMEOUT, tokio_tungstenite::connect_async(&url))
            .await
            .map_err(|_| BrowserError::Unavailable("timed out connecting to Chromium CDP".into()))?
            .map_err(|e| BrowserError::Unavailable(format!("failed to connect to Chromium CDP: {e}")))?;

        let (mut sink, mut stream) = ws.split();
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
        let pending: Arc<Mutex<HashMap<u64, PendingReply>>> = Arc::default();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Value>();
        let closed = Arc::new(AtomicBool::new(false));
        let pacer_wake = Arc::new(Notify::new());
        let shared = Arc::new(Mutex::new(StreamShared {
            meta: PageMeta {
                url: "about:blank".to_owned(),
                title: String::new(),
                loading: false,
                can_go_back: false,
                can_go_forward: false,
            },
            viewport,
            pacer: FramePacer::default(),
            next_subscriber_id: 0,
            subscriber: None,
            pacer_wake: Arc::clone(&pacer_wake),
        }));

        let pending_reader = Arc::clone(&pending);
        let closed_io = Arc::clone(&closed);
        let shared_io = Arc::clone(&shared);
        let io_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    outbound = out_rx.recv() => {
                        let Some(msg) = outbound else { break };
                        if sink.send(Message::Text(msg.into())).await.is_err() {
                            break;
                        }
                    }
                    inbound = stream.next() => {
                        let Some(Ok(msg)) = inbound else { break };
                        let text = match msg {
                            Message::Text(t) => t,
                            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                            Message::Close(_) => break,
                        };
                        let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else {
                            continue;
                        };
                        if let Some(id) = val.get("id").and_then(Value::as_u64) {
                            let sender = pending_reader.locked().remove(&id);
                            if let Some(tx) = sender {
                                let res = if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
                                    let msg = err["message"].as_str().unwrap_or("CDP command error");
                                    Err(BrowserError::Internal(format!("CDP error: {msg}")))
                                } else {
                                    Ok(val.get("result").cloned().unwrap_or(Value::Null))
                                };
                                let _ = tx.send(res);
                            }
                        } else if val.get("method").and_then(Value::as_str).is_some() {
                            let _ = event_tx.send(val);
                        }
                    }
                }
            }
            if !closed_io.swap(true, Ordering::AcqRel) {
                let (old_sub, wake) = {
                    let mut guard = shared_io.locked();
                    guard.pacer.stop();
                    (guard.subscriber.take(), Arc::clone(&guard.pacer_wake))
                };
                wake.notify_waiters();
                if let Some(sub) = old_sub {
                    let _ = sub.tx.try_send(json!({"type": "closed", "reason": "browserCrashed"}));
                }
            }
            let drained: Vec<_> = pending_reader.locked().drain().map(|(_, tx)| tx).collect();
            for tx in drained {
                let _ = tx.send(Err(BrowserError::Unavailable("CDP connection closed".into())));
            }
        });

        let client = Arc::new(Self {
            bot_id,
            cdp_port,
            page_session_id: OnceLock::new(),
            main_frame_id: Mutex::default(),
            next_id: AtomicU64::new(1),
            out_tx,
            pending,
            network_endpoints: Mutex::default(),
            shared,
            locks,
            policy_ctx,
            resolver,
            closed,
            io_task: Mutex::new(Some(io_task)),
            event_task: Mutex::new(None),
            pacer_task: Mutex::new(None),
        });

        let client_events = Arc::clone(&client);
        let event_handle = tokio::spawn(async move {
            while let Some(ev) = event_rx.recv().await {
                if client_events.closed.load(Ordering::Acquire) {
                    break;
                }
                client_events.handle_event(&ev);
            }
        });
        *client.event_task.locked() = Some(event_handle);

        let client_pacer = Arc::clone(&client);
        let pacer_handle = tokio::spawn(async move {
            loop {
                if client_pacer.closed.load(Ordering::Acquire) {
                    break;
                }
                let (delay, pending_emit) = {
                    let mut guard = client_pacer.shared.locked();
                    let now = Instant::now();
                    let pending_emit = if let Some(sub) = guard.subscriber.as_ref() {
                        let sub_id = sub.id;
                        let tx = sub.tx.clone();
                        guard.pacer.try_flush_pending(now).map(|emitted| (sub_id, tx, emitted))
                    } else {
                        None
                    };
                    let delay = if pending_emit.is_some() { None } else { guard.pacer.next_flush_delay(now) };
                    (delay, pending_emit)
                };
                if let Some((sub_id, tx, emitted)) = pending_emit {
                    let _ = client_pacer.deliver_emitted_frame(sub_id, &tx, emitted, false);
                    continue;
                }
                if client_pacer.closed.load(Ordering::Acquire) {
                    break;
                }
                match delay {
                    Some(d) if !d.is_zero() => {
                        tokio::select! {
                            () = tokio::time::sleep(d) => {}
                            () = pacer_wake.notified() => {}
                        }
                    }
                    Some(_) => tokio::task::yield_now().await,
                    None => pacer_wake.notified().await,
                }
            }
        });
        *client.pacer_task.locked() = Some(pacer_handle);

        if let Err(err) = client.setup_page_session(viewport).await {
            client.shutdown();
            return Err(err);
        }
        Ok(client)
    }

    pub fn cdp_port(&self) -> u16 {
        self.cdp_port
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn meta(&self) -> PageMeta {
        self.shared.locked().meta.clone()
    }

    pub fn viewport(&self) -> Viewport {
        self.shared.locked().viewport
    }

    async fn setup_page_session(&self, viewport: Viewport) -> Result<(), BrowserError> {
        let targets = self.send_raw(None, "Target.getTargets", json!({})).await?;
        let existing_target = targets["targetInfos"]
            .as_array()
            .and_then(|arr| arr.iter().find(|t| t["type"].as_str() == Some("page")))
            .and_then(|t| t["targetId"].as_str())
            .map(str::to_owned);

        let target_id = if let Some(id) = existing_target {
            id
        } else {
            let created = self.send_raw(None, "Target.createTarget", json!({"url": "about:blank"})).await?;
            created["targetId"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| BrowserError::Unavailable("CDP Target.createTarget returned no targetId".into()))?
        };

        let attached =
            self.send_raw(None, "Target.attachToTarget", json!({"targetId": target_id, "flatten": true})).await?;
        let sid = attached["sessionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| BrowserError::Unavailable("CDP Target.attachToTarget returned no sessionId".into()))?;
        let _ = self.page_session_id.set(sid.clone());

        self.send_page("Page.enable", json!({})).await?;
        self.enable_network(Some(&sid)).await?;
        self.enable_fetch(Some(&sid)).await?;
        // Enforce browser-level auto-attach so popups, new tabs, and OOPIFs pause until Fetch is armed.
        self.send_raw(
            None,
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
        )
        .await?;
        self.set_viewport(viewport).await?;
        let _ = self.refresh_navigation_state().await;
        Ok(())
    }

    async fn enable_fetch(&self, session_id: Option<&str>) -> Result<(), BrowserError> {
        self.send_raw(
            session_id,
            "Fetch.enable",
            json!({
                "patterns": [
                    {
                        "urlPattern": "*",
                        "requestStage": "Request"
                    },
                    {
                        "urlPattern": "*",
                        "requestStage": "Response"
                    }
                ]
            }),
        )
        .await?;
        Ok(())
    }

    async fn enable_network(&self, session_id: Option<&str>) -> Result<(), BrowserError> {
        self.send_raw(session_id, "Network.enable", json!({})).await?;
        Ok(())
    }

    fn page_sid(&self) -> Result<&str, BrowserError> {
        self.page_session_id
            .get()
            .map(String::as_str)
            .ok_or_else(|| BrowserError::Unavailable("CDP page session is not attached".into()))
    }

    async fn send_page(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
        let sid = self.page_sid()?;
        self.send_raw(Some(sid), method, params).await
    }

    async fn send_raw(&self, session_id: Option<&str>, method: &str, params: Value) -> Result<Value, BrowserError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(BrowserError::Unavailable("CDP connection closed".into()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut req = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            req["sessionId"] = json!(sid);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.locked().insert(id, tx);
        if self.out_tx.send(req.to_string()).await.is_err() {
            self.pending.locked().remove(&id);
            return Err(BrowserError::Unavailable("CDP outbound channel closed".into()));
        }
        match tokio::time::timeout(CDP_CMD_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BrowserError::Unavailable("CDP response dropped".into())),
            Err(_) => {
                self.pending.locked().remove(&id);
                Err(BrowserError::Unavailable(format!("CDP `{method}` timed out")))
            }
        }
    }

    pub async fn navigate(&self, url: &str) -> Result<PageMeta, BrowserError> {
        {
            let mut guard = self.shared.locked();
            guard.meta.loading = true;
        }
        self.emit_meta_to_subscriber();
        let res = self.send_page("Page.navigate", json!({"url": url})).await?;
        if let Some(err_text) = res.get("errorText").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let mut guard = self.shared.locked();
            guard.meta.loading = false;
            drop(guard);
            self.emit_meta_to_subscriber();
            return Err(BrowserError::Forbidden(format!("navigation blocked: {err_text}")));
        }
        {
            let mut guard = self.shared.locked();
            url.clone_into(&mut guard.meta.url);
            guard.meta.loading = false;
        }
        let _ = self.refresh_navigation_state().await;
        Ok(self.meta())
    }

    pub async fn history_action(&self, action: NavAction) -> Result<PageMeta, BrowserError> {
        match action {
            NavAction::Reload => {
                let current_url = self.meta().url;
                let ctx = (self.policy_ctx)();
                policy::validate_url(&current_url, &ctx, true, self.resolver.as_ref()).await?;
                self.send_page("Page.reload", json!({})).await?;
            }
            NavAction::Back | NavAction::Forward => {
                let history = self.send_page("Page.getNavigationHistory", json!({})).await?;
                let current_idx = history["currentIndex"]
                    .as_i64()
                    .ok_or_else(|| BrowserError::Internal("invalid CDP navigation history".into()))?;
                let entries = history["entries"]
                    .as_array()
                    .ok_or_else(|| BrowserError::Internal("invalid CDP navigation entries".into()))?;
                let target_idx = match action {
                    NavAction::Back => current_idx - 1,
                    NavAction::Forward => current_idx + 1,
                    NavAction::Reload => unreachable!(),
                };
                if target_idx < 0 || usize::try_from(target_idx).is_err() {
                    return Err(BrowserError::BadRequest("no navigation history entry in that direction".into()));
                }
                let idx_usize = usize::try_from(target_idx)
                    .map_err(|_| BrowserError::BadRequest("invalid navigation history index".into()))?;
                let entry = entries
                    .get(idx_usize)
                    .ok_or_else(|| BrowserError::BadRequest("no navigation history entry in that direction".into()))?;
                let entry_id = entry["id"]
                    .as_i64()
                    .ok_or_else(|| BrowserError::Internal("navigation history entry missing id".into()))?;
                let target_url = entry["url"].as_str().unwrap_or("about:blank");
                let ctx = (self.policy_ctx)();
                policy::validate_url(target_url, &ctx, true, self.resolver.as_ref()).await?;
                self.send_page("Page.navigateToHistoryEntry", json!({"entryId": entry_id})).await?;
            }
        }
        let _ = self.refresh_navigation_state().await;
        Ok(self.meta())
    }

    pub async fn set_viewport(&self, viewport: Viewport) -> Result<(), BrowserError> {
        self.send_page(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport.width,
                "height": viewport.height,
                "deviceScaleFactor": 1,
                "mobile": false,
            }),
        )
        .await?;
        let streaming = {
            let mut guard = self.shared.locked();
            guard.viewport = viewport;
            guard.pacer.streaming
        };
        if streaming {
            self.start_screencast(viewport).await?;
        }
        Ok(())
    }

    pub async fn start_screencast(&self, viewport: Viewport) -> Result<(), BrowserError> {
        self.send_page(
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": SCREENCAST_QUALITY,
                "maxWidth": viewport.width,
                "maxHeight": viewport.height,
                "everyNthFrame": 1,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn stop_screencast(&self) -> Result<(), BrowserError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.send_page("Page.stopScreencast", json!({})).await?;
        Ok(())
    }

    pub async fn dispatch_input(&self, event: &BrowserInputEvent) -> Result<(), BrowserError> {
        match event {
            BrowserInputEvent::Mouse { kind, x, y, button, click_count, modifiers } => {
                let cdp_type = match kind {
                    MouseKind::Move => "mouseMoved",
                    MouseKind::Down => "mousePressed",
                    MouseKind::Up => "mouseReleased",
                };
                let cdp_button = match kind {
                    MouseKind::Move => button.as_deref().unwrap_or("none"),
                    MouseKind::Down | MouseKind::Up => button.as_deref().unwrap_or("left"),
                };
                let clicks = match kind {
                    MouseKind::Move => click_count.unwrap_or(0),
                    MouseKind::Down | MouseKind::Up => click_count.unwrap_or(1),
                };
                self.send_page(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": cdp_type,
                        "x": x,
                        "y": y,
                        "button": cdp_button,
                        "clickCount": clicks,
                        "modifiers": modifiers.unwrap_or(0),
                    }),
                )
                .await?;
            }
            BrowserInputEvent::Wheel { x, y, dx, dy } => {
                self.send_page(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseWheel",
                        "x": x,
                        "y": y,
                        "deltaX": dx,
                        "deltaY": dy,
                    }),
                )
                .await?;
            }
            BrowserInputEvent::Key { kind, key, code, modifiers } => {
                let cdp_type = if kind == "down" { "keyDown" } else { "keyUp" };
                let mut params = json!({
                    "type": cdp_type,
                    "key": key,
                    "code": code,
                    "modifiers": modifiers.unwrap_or(0),
                });
                if let Some(vk) = virtual_key_code(key) {
                    params["windowsVirtualKeyCode"] = json!(vk);
                }
                if kind == "down" && key == "Enter" {
                    params["text"] = json!("\r");
                }
                self.send_page("Input.dispatchKeyEvent", params).await?;
            }
            BrowserInputEvent::Text { text } | BrowserInputEvent::Paste { text } => {
                if !text.is_empty() {
                    self.send_page("Input.insertText", json!({"text": text})).await?;
                }
            }
        }
        Ok(())
    }

    /// Attaches a stream subscriber and begins screencast streaming. Returns the allocated subscriber ID, any
    /// superseded subscriber so the caller can close it with a `closed` event, and the initial `meta` event.
    pub async fn attach_subscriber(
        &self,
        tx: mpsc::Sender<Value>,
    ) -> Result<(u64, Option<mpsc::Sender<Value>>, Value), BrowserError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(BrowserError::Unavailable("CDP connection closed".into()));
        }
        let (sub_id, old_tx, meta_ev, viewport) = {
            let mut guard = self.shared.locked();
            guard.next_subscriber_id = guard.next_subscriber_id.saturating_add(1).max(1);
            let sub_id = guard.next_subscriber_id;
            let old = guard.subscriber.replace(ActiveSubscriber { id: sub_id, tx });
            guard.pacer.start();
            let state = self.locks.state(&self.bot_id);
            let meta_ev = guard.meta.to_event(state.as_wire());
            (sub_id, old.map(|prev| prev.tx), meta_ev, guard.viewport)
        };
        if let Err(err) = self.start_screencast(viewport).await {
            let mut guard = self.shared.locked();
            if guard.subscriber.as_ref().is_some_and(|cur| cur.id == sub_id) {
                guard.pacer.stop();
                guard.subscriber = None;
            }
            return Err(err);
        }
        Ok((sub_id, old_tx, meta_ev))
    }

    /// Detaches the active subscriber (only if matching `subscriber_id`) and stops CDP screencast immediately.
    pub fn detach_subscriber(&self, subscriber_id: u64) -> bool {
        let mut guard = self.shared.locked();
        let is_current = guard.subscriber.as_ref().is_some_and(|cur| cur.id == subscriber_id);
        if is_current {
            guard.subscriber = None;
            guard.pacer.stop();
        }
        is_current
    }

    pub fn ack_frame(&self, seq: u64) -> bool {
        let now = Instant::now();
        let (accepted, ready, wake) = {
            let mut guard = self.shared.locked();
            let (accepted, ready) = guard.pacer.ack(seq, now);
            let sub = guard.subscriber.as_ref().map(|s| (s.id, s.tx.clone()));
            let wake = Arc::clone(&guard.pacer_wake);
            (accepted, ready.zip(sub), wake)
        };
        if let Some((emitted, (sub_id, tx))) = ready {
            let _ = self.deliver_emitted_frame(sub_id, &tx, emitted, true);
        } else if accepted {
            wake.notify_one();
        }
        accepted
    }

    fn deliver_emitted_frame(
        &self,
        sub_id: u64,
        tx: &mpsc::Sender<Value>,
        emitted: EmittedFrame,
        notify_pacer: bool,
    ) -> bool {
        let EmittedFrame { seq, event, raw } = emitted;
        match tx.try_send(event) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                let wake = {
                    let mut guard = self.shared.locked();
                    if guard.subscriber.as_ref().is_some_and(|cur| cur.id == sub_id) {
                        guard.pacer.rollback_emit(seq, raw);
                    }
                    Arc::clone(&guard.pacer_wake)
                };
                if notify_pacer {
                    wake.notify_one();
                }
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                let mut guard = self.shared.locked();
                if guard.subscriber.as_ref().is_some_and(|cur| cur.id == sub_id) {
                    guard.subscriber = None;
                    guard.pacer.stop();
                }
                false
            }
        }
    }

    pub fn emit_meta_to_subscriber(&self) {
        let (tx, ev) = {
            let guard = self.shared.locked();
            let state = self.locks.state(&self.bot_id);
            (guard.subscriber.as_ref().map(|s| s.tx.clone()), guard.meta.to_event(state.as_wire()))
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ev);
        }
    }

    pub fn close_subscriber_with_reason(&self, reason: &str) {
        let (old, wake) = {
            let mut guard = self.shared.locked();
            guard.pacer.stop();
            (guard.subscriber.take(), Arc::clone(&guard.pacer_wake))
        };
        wake.notify_waiters();
        if let Some(sub) = old {
            let _ = sub.tx.try_send(json!({"type": "closed", "reason": reason}));
        }
    }

    pub fn shutdown(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.close_subscriber_with_reason("browserStopped");
        if let Some(h) = self.pacer_task.locked().take() {
            h.abort();
        }
        if let Some(h) = self.event_task.locked().take() {
            h.abort();
        }
        if let Some(h) = self.io_task.locked().take() {
            h.abort();
        }
        let drained: Vec<_> = self.pending.locked().drain().map(|(_, tx)| tx).collect();
        for tx in drained {
            let _ = tx.send(Err(BrowserError::Unavailable("CDP client shut down".into())));
        }
    }

    async fn refresh_navigation_state(&self) -> Result<(), BrowserError> {
        let history = self.send_page("Page.getNavigationHistory", json!({})).await?;
        let current_idx = history["currentIndex"].as_i64().unwrap_or(0);
        let entries = history["entries"].as_array();
        if let Some(entries) = entries {
            let idx = usize::try_from(current_idx).ok();
            let current = idx.and_then(|i| entries.get(i));
            let mut guard = self.shared.locked();
            if let Some(entry) = current {
                if let Some(u) = entry["url"].as_str().filter(|s| !s.is_empty()) {
                    u.clone_into(&mut guard.meta.url);
                }
                if let Some(t) = entry["title"].as_str() {
                    t.clone_into(&mut guard.meta.title);
                }
            }
            guard.meta.can_go_back = current_idx > 0;
            guard.meta.can_go_forward = idx.is_some_and(|i| i + 1 < entries.len());
        }
        self.emit_meta_to_subscriber();
        Ok(())
    }

    fn handle_event(self: &Arc<Self>, ev: &Value) {
        let Some(method) = ev.get("method").and_then(Value::as_str) else {
            return;
        };
        let session_id = ev.get("sessionId").and_then(Value::as_str).map(str::to_owned);
        let params = ev.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "Fetch.requestPaused" => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.handle_fetch_paused(session_id, params).await;
                });
            }
            "Network.responseReceived" => {
                self.handle_network_response(session_id, &params);
            }
            "Target.attachedToTarget" => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.handle_target_attached(params).await;
                });
            }
            "Page.screencastFrame" => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.handle_screencast_frame(session_id, params).await;
                });
            }
            "Page.frameStartedLoading" => {
                let frame_id = params["frameId"].as_str();
                if self.is_main_frame(frame_id) {
                    self.shared.locked().meta.loading = true;
                    self.emit_meta_to_subscriber();
                }
            }
            "Page.frameStoppedLoading" | "Page.loadEventFired" => {
                let frame_id = params["frameId"].as_str();
                if frame_id.is_none() || self.is_main_frame(frame_id) {
                    self.shared.locked().meta.loading = false;
                    let this = Arc::clone(self);
                    tokio::spawn(async move {
                        let _ = this.refresh_navigation_state().await;
                    });
                }
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                if frame.get("parentId").is_none_or(Value::is_null) {
                    if let Some(fid) = frame["id"].as_str() {
                        *self.main_frame_id.locked() = Some(fid.to_owned());
                    }
                    if let Some(url) = frame["url"].as_str() {
                        url.clone_into(&mut self.shared.locked().meta.url);
                    }
                    let this = Arc::clone(self);
                    tokio::spawn(async move {
                        let _ = this.refresh_navigation_state().await;
                    });
                }
            }
            "Page.navigatedWithinDocument" => {
                let frame_id = params["frameId"].as_str();
                if self.is_main_frame(frame_id) {
                    if let Some(url) = params["url"].as_str() {
                        url.clone_into(&mut self.shared.locked().meta.url);
                    }
                    let this = Arc::clone(self);
                    tokio::spawn(async move {
                        let _ = this.refresh_navigation_state().await;
                    });
                }
            }
            _ => {}
        }
    }

    fn is_main_frame(&self, frame_id: Option<&str>) -> bool {
        let Some(fid) = frame_id else {
            return true;
        };
        let guard = self.main_frame_id.locked();
        guard.as_deref().is_none_or(|main| main == fid)
    }

    async fn handle_target_attached(&self, params: Value) {
        let Some(child_sid) = params["sessionId"].as_str() else {
            return;
        };
        let waiting = params["waitingForDebugger"].as_bool().unwrap_or(false);
        if self.page_session_id.get().is_some_and(|main| main == child_sid) {
            if waiting {
                let _ = self.send_raw(Some(child_sid), "Runtime.runIfWaitingForDebugger", json!({})).await;
            }
            return;
        }
        let target_id = params["targetInfo"]["targetId"].as_str();
        if let Err(err) = self.enable_fetch(Some(child_sid)).await {
            tracing::warn!(
                bot = %self.bot_id,
                child_session = child_sid,
                error = %err,
                "child target Fetch.enable failed; closing child target fail-closed"
            );
            if let Some(tid) = target_id {
                let _ = self.send_raw(None, "Target.closeTarget", json!({"targetId": tid})).await;
            } else {
                let _ = self.send_raw(None, "Target.detachFromTarget", json!({"sessionId": child_sid})).await;
            }
            return;
        }
        let _ = self.enable_network(Some(child_sid)).await;
        if waiting {
            let _ = self.send_raw(Some(child_sid), "Runtime.runIfWaitingForDebugger", json!({})).await;
        }
    }

    fn handle_network_response(self: &Arc<Self>, session_id: Option<String>, params: &Value) {
        let response = &params["response"];
        let raw_ip = response["remoteIPAddress"].as_str().unwrap_or_default().trim();
        if raw_ip.is_empty() {
            return;
        }
        let url = response["url"].as_str().unwrap_or_default();
        let port = response["remotePort"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
            .or_else(|| Url::parse(url).ok().and_then(|u| u.port_or_known_default()))
            .unwrap_or(0);
        let parsed_ip = policy::parse_remote_ip(raw_ip);
        if let Some(ip) = parsed_ip
            && let Some(req_id) = params["requestId"].as_str()
        {
            let mut guard = self.network_endpoints.locked();
            if guard.len() >= MAX_TRACKED_NETWORK_ENDPOINTS {
                guard.clear();
            }
            guard.insert(req_id.to_owned(), (ip, port));
        }
        let ctx = (self.policy_ctx)();
        let check = match parsed_ip {
            Some(ip) => policy::check_ip_and_port(ip, port, &ctx),
            None => Err(BrowserError::Forbidden("unparseable response remoteIPAddress".into())),
        };
        if let Err(err) = check {
            tracing::warn!(
                bot = %self.bot_id,
                url = %sanitize_url_for_log(url),
                port,
                reason = %err,
                "aborted CDP response from disallowed remoteIPAddress"
            );
            let is_main_doc =
                params["type"].as_str() == Some("Document") && self.is_main_frame(params["frameId"].as_str());
            let sid = session_id.or_else(|| self.page_session_id.get().cloned());
            let this = Arc::clone(self);
            tokio::spawn(async move {
                if let Some(sid_ref) = sid.as_deref() {
                    let _ = this.send_raw(Some(sid_ref), "Page.stopLoading", json!({})).await;
                    if is_main_doc {
                        let _ = this.send_raw(Some(sid_ref), "Page.navigate", json!({"url": "about:blank"})).await;
                    }
                }
            });
        }
    }

    async fn handle_fetch_paused(&self, session_id: Option<String>, params: Value) {
        let Some(request_id) = params["requestId"].as_str() else {
            return;
        };
        let url = params["request"]["url"].as_str().unwrap_or_default();
        let resource_type = params["resourceType"].as_str();
        let is_top_level = resource_type.is_none_or(|t| matches!(t, "Document" | "SubDocument"));
        let ctx = (self.policy_ctx)();
        let sid = session_id.as_deref().or_else(|| self.page_session_id.get().map(String::as_str));

        if let Some(err_reason) = params.get("responseErrorReason").and_then(Value::as_str) {
            let _ = self
                .send_raw(sid, "Fetch.failRequest", json!({"requestId": request_id, "errorReason": err_reason}))
                .await;
            return;
        }

        if let Some(status_code) = params.get("responseStatusCode").and_then(Value::as_u64) {
            match self.check_fetch_response(url, is_top_level, status_code, &params, &ctx).await {
                Ok(()) => {
                    let _ = self.send_raw(sid, "Fetch.continueResponse", json!({"requestId": request_id})).await;
                }
                Err(err) => {
                    tracing::warn!(
                        bot = %self.bot_id,
                        url = %sanitize_url_for_log(url),
                        resource = resource_type.unwrap_or("unknown"),
                        reason = %err,
                        "blocked CDP response by SSRF policy"
                    );
                    let _ = self
                        .send_raw(
                            sid,
                            "Fetch.failRequest",
                            json!({"requestId": request_id, "errorReason": "BlockedByClient"}),
                        )
                        .await;
                }
            }
            return;
        }

        match policy::validate_url(url, &ctx, is_top_level, self.resolver.as_ref()).await {
            Ok(()) => {
                let _ = self.send_raw(sid, "Fetch.continueRequest", json!({"requestId": request_id})).await;
            }
            Err(err) => {
                tracing::warn!(
                    bot = %self.bot_id,
                    url = %sanitize_url_for_log(url),
                    resource = resource_type.unwrap_or("unknown"),
                    reason = %err,
                    "blocked CDP fetch request by SSRF policy"
                );
                let _ = self
                    .send_raw(
                        sid,
                        "Fetch.failRequest",
                        json!({"requestId": request_id, "errorReason": "BlockedByClient"}),
                    )
                    .await;
            }
        }
    }

    async fn check_fetch_response(
        &self,
        url: &str,
        is_top_level: bool,
        status_code: u64,
        params: &Value,
        ctx: &PolicyContext,
    ) -> Result<(), BrowserError> {
        let tracked =
            params.get("networkId").and_then(Value::as_str).and_then(|nid| self.network_endpoints.locked().remove(nid));
        if let Some((ip, port)) = tracked {
            policy::check_ip_and_port(ip, port, ctx)?;
        } else if let Some(raw_ip) = params.get("remoteIPAddress").and_then(Value::as_str).map(str::trim)
            && !raw_ip.is_empty()
        {
            let ip = policy::parse_remote_ip(raw_ip)
                .ok_or_else(|| BrowserError::Forbidden("unparseable response remoteIPAddress".into()))?;
            let port = Url::parse(url).ok().and_then(|u| u.port_or_known_default()).unwrap_or(0);
            policy::check_ip_and_port(ip, port, ctx)?;
        }

        policy::validate_url(url, ctx, is_top_level, self.resolver.as_ref()).await?;

        if (300..400).contains(&status_code)
            && let Some(headers) = params.get("responseHeaders").and_then(Value::as_array)
        {
            for hdr in headers {
                if hdr["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("location"))
                    && let Some(loc) = hdr["value"].as_str().map(str::trim).filter(|s| !s.is_empty())
                {
                    let resolved = if let Ok(base) = Url::parse(url)
                        && let Ok(joined) = base.join(loc)
                    {
                        joined.to_string()
                    } else {
                        loc.to_owned()
                    };
                    policy::validate_url(&resolved, ctx, is_top_level, self.resolver.as_ref()).await?;
                }
            }
        }
        Ok(())
    }

    async fn handle_screencast_frame(&self, session_id: Option<String>, params: Value) {
        let sid = session_id.as_deref().or_else(|| self.page_session_id.get().map(String::as_str));
        if let Some(frame_ack_id) = params.get("sessionId").and_then(Value::as_i64) {
            let _ = self.send_raw(sid, "Page.screencastFrameAck", json!({"sessionId": frame_ack_id})).await;
        }

        let (streaming, viewport) = {
            let guard = self.shared.locked();
            (guard.pacer.streaming, guard.viewport)
        };
        if !streaming {
            return;
        }
        let Some(data_b64) = params["data"].as_str() else {
            return;
        };
        if data_b64.len() > MAX_RAW_BASE64_BYTES {
            tracing::debug!(bot = %self.bot_id, "dropped oversized raw screencast base64 frame");
            return;
        }
        let Ok(raw_bytes) = B64.decode(data_b64) else {
            return;
        };
        let final_b64 = if raw_bytes.len() <= MAX_FRAME_BYTES {
            data_b64.to_owned()
        } else {
            let Ok(Some(recompressed)) = tokio::task::spawn_blocking(move || compress_jpeg_to_cap(&raw_bytes)).await
            else {
                return;
            };
            B64.encode(recompressed)
        };

        let w = clamp_dim(params["metadata"]["deviceWidth"].as_f64(), viewport.width, super::MAX_VIEWPORT_WIDTH);
        let h = clamp_dim(params["metadata"]["deviceHeight"].as_f64(), viewport.height, super::MAX_VIEWPORT_HEIGHT);
        let ts = now_epoch_ms();
        let frame = BufferedFrame { data: final_b64, w, h, ts };

        let (emitted, wake) = {
            let mut guard = self.shared.locked();
            let emitted = guard.pacer.push_frame(frame, Instant::now());
            let sub = guard.subscriber.as_ref().map(|s| (s.id, s.tx.clone()));
            (emitted.zip(sub), Arc::clone(&guard.pacer_wake))
        };
        if let Some((emitted, (sub_id, tx))) = emitted {
            let _ = self.deliver_emitted_frame(sub_id, &tx, emitted, true);
        } else {
            wake.notify_one();
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is finite and clamped to 1..=max (<= 1280)"
)]
fn clamp_dim(raw: Option<f64>, fallback: u32, max: u32) -> u32 {
    match raw {
        Some(v) if v.is_finite() && v >= 1.0 => (v.round().min(f64::from(max))) as u32,
        _ => fallback,
    }
}

fn virtual_key_code(key: &str) -> Option<u32> {
    match key {
        "Backspace" => Some(8),
        "Tab" => Some(9),
        "Enter" => Some(13),
        "Escape" => Some(27),
        "ArrowLeft" => Some(37),
        "ArrowUp" => Some(38),
        "ArrowRight" => Some(39),
        "ArrowDown" => Some(40),
        "Delete" => Some(46),
        _ => None,
    }
}

fn now_epoch_ms() -> u64 {
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn compress_jpeg_to_cap(raw: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory_with_format(raw, ImageFormat::Jpeg).ok()?;
    for quality in [55_u8, 40, 25] {
        let mut buf = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
        if encoder.encode_image(&img).is_ok() && buf.len() <= MAX_FRAME_BYTES {
            return Some(buf);
        }
    }
    for (num, den) in [(3_u32, 4_u32), (1, 2), (3, 8)] {
        let w = img.width().saturating_mul(num) / den;
        let h = img.height().saturating_mul(num) / den;
        if w == 0 || h == 0 {
            continue;
        }
        let resized = img.resize(w, h, image::imageops::FilterType::Triangle);
        for quality in [45_u8, 30] {
            let mut buf = Vec::new();
            let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
            if encoder.encode_image(&resized).is_ok() && buf.len() <= MAX_FRAME_BYTES {
                return Some(buf);
            }
        }
    }
    None
}

#[cfg(test)]
pub mod mock_cdp {
    use super::*;
    use tokio::net::TcpListener;

    #[derive(Clone, Debug)]
    pub struct RecordedCall {
        pub method: String,
        pub session_id: Option<String>,
        pub params: Value,
    }

    struct MockState {
        calls: Vec<RecordedCall>,
        history: Vec<(i64, String, String)>,
        current_index: usize,
        failures: Vec<(Option<String>, String, String)>,
    }

    /// Lightweight in-memory CDP WebSocket server for deterministic unit and API integration tests.
    pub struct MockCdp {
        port: u16,
        ws_path: String,
        state: Arc<Mutex<MockState>>,
        event_tx: mpsc::UnboundedSender<Value>,
        call_notify: Arc<Notify>,
        crash_notify: Arc<Notify>,
        task: JoinHandle<()>,
    }

    impl MockCdp {
        pub async fn start() -> Arc<Self> {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock CDP");
            let port = listener.local_addr().expect("local addr").port();
            let ws_path = "/devtools/browser/mock-browser".to_owned();
            let state = Arc::new(Mutex::new(MockState {
                calls: Vec::new(),
                history: vec![(1, "about:blank".to_owned(), String::new())],
                current_index: 0,
                failures: Vec::new(),
            }));
            let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Value>();
            let call_notify = Arc::new(Notify::new());
            let crash_notify = Arc::new(Notify::new());

            let state_srv = Arc::clone(&state);
            let notify_srv = Arc::clone(&call_notify);
            let crash_srv = Arc::clone(&crash_notify);
            let task = tokio::spawn(async move {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut rx) = ws.split();
                loop {
                    tokio::select! {
                        () = crash_srv.notified() => {
                            let _ = sink.close().await;
                            break;
                        }
                        ev = event_rx.recv() => {
                            let Some(ev) = ev else { break };
                            if sink.send(Message::Text(ev.to_string().into())).await.is_err() {
                                break;
                            }
                        }
                        msg = rx.next() => {
                            let Some(Ok(msg)) = msg else { break };
                            let Message::Text(text) = msg else { continue };
                            let Ok(req) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                            let id = req["id"].as_u64().unwrap_or(0);
                            let method = req["method"].as_str().unwrap_or_default().to_owned();
                            let sid = req["sessionId"].as_str().map(str::to_owned);
                            let params = req.get("params").cloned().unwrap_or(Value::Null);

                            let (fail_msg, reply) = {
                                let mut guard = state_srv.locked();
                                guard.calls.push(RecordedCall {
                                    method: method.clone(),
                                    session_id: sid.clone(),
                                    params: params.clone(),
                                });
                                let fail_msg = guard
                                    .failures
                                    .iter()
                                    .find(|(fsid, fmethod, _)| *fsid == sid && *fmethod == method)
                                    .map(|(_, _, msg)| msg.clone());
                                let reply = match method.as_str() {
                                    "Target.getTargets" => {
                                        let (_, url, title) = guard.history[guard.current_index].clone();
                                        json!({"targetInfos": [{"targetId": "target-1", "type": "page", "url": url, "title": title}]})
                                    }
                                    "Target.attachToTarget" => json!({"sessionId": "page-session-1"}),
                                    "Target.createTarget" => json!({"targetId": "target-1"}),
                                    "Page.navigate" => {
                                        let url = params["url"].as_str().unwrap_or("about:blank").to_owned();
                                        let next_id = i64::try_from(guard.history.len() + 1).unwrap_or(99);
                                        let title = format!("Title:{url}");
                                        let trunc = guard.current_index + 1;
                                        guard.history.truncate(trunc);
                                        guard.history.push((next_id, url, title));
                                        guard.current_index = guard.history.len() - 1;
                                        json!({"frameId": "main-frame"})
                                    }
                                    "Page.getNavigationHistory" => {
                                        let entries: Vec<Value> = guard
                                            .history
                                            .iter()
                                            .map(|(eid, url, title)| json!({"id": eid, "url": url, "title": title}))
                                            .collect();
                                        json!({"currentIndex": guard.current_index, "entries": entries})
                                    }
                                    "Page.navigateToHistoryEntry" => {
                                        let target_id = params["entryId"].as_i64().unwrap_or(0);
                                        if let Some(pos) = guard.history.iter().position(|(eid, _, _)| *eid == target_id) {
                                            guard.current_index = pos;
                                        }
                                        json!({})
                                    }
                                    _ => json!({}),
                                };
                                (fail_msg, reply)
                            };
                            notify_srv.notify_waiters();
                            let resp = match fail_msg {
                                Some(err_msg) => json!({"id": id, "error": {"code": -32000, "message": err_msg}}),
                                None => json!({"id": id, "result": reply}),
                            };
                            if sink.send(Message::Text(resp.to_string().into())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });

            Arc::new(Self { port, ws_path, state, event_tx, call_notify, crash_notify, task })
        }

        pub fn port(&self) -> u16 {
            self.port
        }

        pub fn ws_path(&self) -> &str {
            &self.ws_path
        }

        pub fn fail_method(&self, session_id: Option<&str>, method: &str, msg: &str) {
            self.state.locked().failures.push((session_id.map(str::to_owned), method.to_owned(), msg.to_owned()));
        }

        pub fn simulate_crash(&self) {
            self.crash_notify.notify_waiters();
        }

        pub fn calls(&self) -> Vec<RecordedCall> {
            self.state.locked().calls.clone()
        }

        pub fn send_event(&self, session_id: Option<&str>, method: &str, params: &Value) {
            let mut ev = json!({"method": method, "params": params});
            if let Some(sid) = session_id {
                ev["sessionId"] = json!(sid);
            }
            let _ = self.event_tx.send(ev);
        }

        pub fn inject_screencast_frame(&self, ack_id: i64, bytes: &[u8], w: u32, h: u32) {
            self.send_event(
                Some("page-session-1"),
                "Page.screencastFrame",
                &json!({
                    "data": B64.encode(bytes),
                    "sessionId": ack_id,
                    "metadata": {"deviceWidth": w, "deviceHeight": h}
                }),
            );
        }

        pub fn inject_fetch_request(&self, request_id: &str, url: &str, resource_type: &str) {
            self.send_event(
                Some("page-session-1"),
                "Fetch.requestPaused",
                &json!({
                    "requestId": request_id,
                    "request": {"url": url},
                    "resourceType": resource_type,
                }),
            );
        }

        pub fn inject_target_attached(&self, child_sid: &str, target_id: &str, target_type: &str, waiting: bool) {
            self.send_event(
                None,
                "Target.attachedToTarget",
                &json!({
                    "sessionId": child_sid,
                    "waitingForDebugger": waiting,
                    "targetInfo": {"targetId": target_id, "type": target_type, "url": "about:blank"},
                }),
            );
        }

        pub fn inject_network_response(
            &self,
            request_id: &str,
            url: &str,
            resource_type: &str,
            remote_ip: &str,
            remote_port: u16,
        ) {
            self.send_event(
                Some("page-session-1"),
                "Network.responseReceived",
                &json!({
                    "requestId": request_id,
                    "frameId": "main-frame",
                    "type": resource_type,
                    "response": {
                        "url": url,
                        "remoteIPAddress": remote_ip,
                        "remotePort": remote_port,
                    },
                }),
            );
        }

        pub fn inject_fetch_response(
            &self,
            request_id: &str,
            url: &str,
            resource_type: &str,
            status_code: u16,
            network_id: Option<&str>,
            headers: &[(&str, &str)],
        ) {
            let hdr_json: Vec<Value> = headers.iter().map(|(k, v)| json!({"name": k, "value": v})).collect();
            let mut params = json!({
                "requestId": request_id,
                "request": {"url": url},
                "resourceType": resource_type,
                "responseStatusCode": status_code,
                "responseHeaders": hdr_json,
            });
            if let Some(nid) = network_id {
                params["networkId"] = json!(nid);
            }
            self.send_event(Some("page-session-1"), "Fetch.requestPaused", &params);
        }

        pub async fn wait_for_call<F>(&self, predicate: F, timeout_dur: Duration) -> Option<RecordedCall>
        where
            F: Fn(&RecordedCall) -> bool,
        {
            let deadline = Instant::now() + timeout_dur;
            loop {
                if let Some(found) = self.state.locked().calls.iter().find(|c| predicate(c)).cloned() {
                    return Some(found);
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                let _ = tokio::time::timeout(remaining, self.call_notify.notified()).await;
            }
        }
    }

    impl Drop for MockCdp {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock_cdp::MockCdp;
    use super::*;
    use std::future::Future;
    use std::net::IpAddr;
    use std::pin::Pin;

    struct StaticDns(Vec<IpAddr>);

    impl DnsResolver for StaticDns {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, BrowserError>> + Send + 'a>> {
            Box::pin(async move { Ok(self.0.clone()) })
        }
    }

    fn tiny_jpeg(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([
                u8::try_from(x % 255).unwrap_or(0),
                u8::try_from(y % 255).unwrap_or(0),
                u8::try_from((x + y) % 255).unwrap_or(0),
            ])
        });
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(&mut buf, 95).encode_image(&img).unwrap();
        buf
    }

    #[tokio::test]
    async fn cdp_fetch_blocks_ssrf_and_allows_public_and_dev_server_requests() {
        let mock = MockCdp::start().await;
        let locks = Arc::new(BrowserLockTable::default());
        let port = mock.port();
        let policy_ctx: PolicyContextFn = Arc::new(move || PolicyContext {
            host_api_port: 19222,
            cdp_ports: vec![port],
            allowed_dev_server_ports: vec![3000],
        });
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));

        let cdp =
            CdpClient::connect("b1".into(), mock.port(), mock.ws_path(), Viewport::default(), locks, policy_ctx, dns)
                .await
                .unwrap();

        assert!(mock.calls().iter().any(|c| c.method == "Fetch.enable"));

        mock.inject_fetch_request("req-meta", "http://169.254.169.254/latest/meta-data/", "XHR");
        let failed = mock
            .wait_for_call(
                |c| c.method == "Fetch.failRequest" && c.params["requestId"] == "req-meta",
                Duration::from_secs(2),
            )
            .await
            .expect("metadata fetch failed");
        assert_eq!(failed.session_id.as_deref(), Some("page-session-1"));
        assert_eq!(failed.params["errorReason"], "BlockedByClient");

        mock.inject_fetch_request("req-cdp", &format!("http://127.0.0.1:{}/json", mock.port()), "Document");
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.failRequest" && c.params["requestId"] == "req-cdp",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );

        mock.inject_fetch_request("req-data-top", "data:text/html,<h1>x</h1>", "Document");
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.failRequest" && c.params["requestId"] == "req-data-top",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );

        mock.inject_fetch_request("req-dev", "http://127.0.0.1:3000/app.js", "Script");
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.continueRequest" && c.params["requestId"] == "req-dev",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );

        mock.inject_fetch_request("req-pub", "https://example.com/", "Document");
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.continueRequest" && c.params["requestId"] == "req-pub",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );

        cdp.shutdown();
    }

    #[tokio::test]
    async fn screencast_pacer_enforces_one_inflight_ack_drops_middle_frames_and_caps_frame_bytes() {
        let mock = MockCdp::start().await;
        let locks = Arc::new(BrowserLockTable::default());
        let policy_ctx: PolicyContextFn = Arc::new(PolicyContext::default);
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));
        let cdp =
            CdpClient::connect("b1".into(), mock.port(), mock.ws_path(), Viewport::default(), locks, policy_ctx, dns)
                .await
                .unwrap();

        let (tx, mut rx) = mpsc::channel(16);
        let (sub_id, _old, meta) = cdp.attach_subscriber(tx).await.unwrap();
        assert_eq!(meta["type"], "meta");

        let frame1 = tiny_jpeg(64, 64);
        let frame2 = tiny_jpeg(80, 80);
        let frame3 = tiny_jpeg(96, 96);

        mock.inject_screencast_frame(1, &frame1, 1280, 720);
        let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(ev1["type"], "frame");
        assert_eq!(ev1["seq"], 1);
        assert_eq!(ev1["mime"], "image/jpeg");

        // Inject two more frames before acking seq=1: frame2 must be overwritten by frame3.
        mock.inject_screencast_frame(2, &frame2, 1280, 720);
        mock.inject_screencast_frame(3, &frame3, 640, 480);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(rx.try_recv().is_err(), "must not send second frame while seq=1 is unacked");

        // Wait past 125ms interval, then ack seq=1 -> frame3 (640x480) arrives as seq=2.
        tokio::time::sleep(Duration::from_millis(130)).await;
        assert!(cdp.ack_frame(1));
        let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(ev2["seq"], 2);
        assert_eq!(ev2["w"], 640);
        assert_eq!(ev2["h"], 480);

        // Oversized uncompressible frame (> 180 KiB) is dropped and never delivered to the subscriber.
        mock.inject_screencast_frame(4, &vec![0xaa_u8; MAX_FRAME_BYTES + 2048], 640, 480);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(cdp.ack_frame(2));
        assert!(rx.try_recv().is_err(), "oversized uncompressible frame must be dropped");

        // Detach triggers stop_screencast cleanly.
        assert!(cdp.detach_subscriber(sub_id));
        cdp.stop_screencast().await.unwrap();
        assert!(mock.wait_for_call(|c| c.method == "Page.stopScreencast", Duration::from_secs(2)).await.is_some());
        cdp.shutdown();
    }

    #[tokio::test]
    async fn blocks_subdocument_data_and_dangerous_subresource_data_mimes() {
        let mock = MockCdp::start().await;
        let locks = Arc::new(BrowserLockTable::default());
        let policy_ctx: PolicyContextFn = Arc::new(PolicyContext::default);
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));
        let cdp =
            CdpClient::connect("b1".into(), mock.port(), mock.ws_path(), Viewport::default(), locks, policy_ctx, dns)
                .await
                .unwrap();

        for (req_id, url, rtype) in [
            ("req-subdoc-html", "data:text/html,<script>alert(1)</script>", "SubDocument"),
            ("req-subdoc-png", "data:image/png;base64,AAAA", "SubDocument"),
            ("req-img-svg", "data:image/svg+xml,<svg onload=alert(1)>", "Image"),
        ] {
            mock.inject_fetch_request(req_id, url, rtype);
            assert!(
                mock.wait_for_call(
                    |c| c.method == "Fetch.failRequest" && c.params["requestId"] == req_id,
                    Duration::from_secs(2),
                )
                .await
                .is_some(),
                "must fail {req_id}"
            );
        }

        mock.inject_fetch_request("req-img-png", "data:image/png;base64,AAAA", "Image");
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.continueRequest" && c.params["requestId"] == "req-img-png",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );
        cdp.shutdown();
    }

    #[tokio::test]
    async fn browser_set_auto_attach_failure_fails_connect_and_child_fetch_failure_closes_target_fail_closed() {
        // 1. Browser-level Target.setAutoAttach failure must abort connection setup.
        let mock_fail = MockCdp::start().await;
        mock_fail.fail_method(None, "Target.setAutoAttach", "auto-attach disabled");
        let locks = Arc::new(BrowserLockTable::default());
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));
        let err = CdpClient::connect(
            "b1".into(),
            mock_fail.port(),
            mock_fail.ws_path(),
            Viewport::default(),
            locks.clone(),
            Arc::new(PolicyContext::default),
            dns.clone(),
        )
        .await;
        assert!(err.is_err(), "connect must fail when browser Target.setAutoAttach fails");

        // 2. Child target whose Fetch.enable fails must be closed fail-closed without resuming debugger.
        let mock = MockCdp::start().await;
        mock.fail_method(Some("child-sid-1"), "Fetch.enable", "unsupported target");
        let cdp = CdpClient::connect(
            "b1".into(),
            mock.port(),
            mock.ws_path(),
            Viewport::default(),
            locks,
            Arc::new(PolicyContext::default),
            dns,
        )
        .await
        .unwrap();

        mock.inject_target_attached("child-sid-1", "popup-1", "page", true);
        let closed = mock
            .wait_for_call(
                |c| c.method == "Target.closeTarget" && c.params["targetId"] == "popup-1",
                Duration::from_secs(2),
            )
            .await;
        assert!(closed.is_some(), "child target without Fetch must be closed");
        assert!(
            !mock.calls().iter().any(
                |c| c.method == "Runtime.runIfWaitingForDebugger" && c.session_id.as_deref() == Some("child-sid-1")
            ),
            "must never resume debugger when Fetch.enable failed"
        );

        // 3. Healthy child target enables Fetch and resumes debugger.
        mock.inject_target_attached("child-sid-2", "popup-2", "page", true);
        assert!(
            mock.wait_for_call(
                |c| c.method == "Runtime.runIfWaitingForDebugger" && c.session_id.as_deref() == Some("child-sid-2"),
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );
        cdp.shutdown();
    }

    #[tokio::test]
    async fn response_stage_and_network_remote_ip_block_dns_rebinding_toctou() {
        let mock = MockCdp::start().await;
        let locks = Arc::new(BrowserLockTable::default());
        let policy_ctx: PolicyContextFn = Arc::new(PolicyContext::default);
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));
        let cdp =
            CdpClient::connect("b1".into(), mock.port(), mock.ws_path(), Viewport::default(), locks, policy_ctx, dns)
                .await
                .unwrap();

        // Simulate DNS rebinding at response time where DNS still looks public but remoteIPAddress is metadata IP.
        mock.inject_network_response("net-rebind", "http://rebind.example/secret", "Document", "169.254.169.254", 80);
        assert!(mock.wait_for_call(|c| c.method == "Page.stopLoading", Duration::from_secs(2)).await.is_some());

        mock.inject_fetch_response(
            "fetch-rebind",
            "http://rebind.example/secret",
            "Document",
            200,
            Some("net-rebind"),
            &[],
        );
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.failRequest" && c.params["requestId"] == "fetch-rebind",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );

        // Response-stage redirect Location to cloud metadata must be rejected.
        mock.inject_fetch_response(
            "fetch-redir",
            "https://example.com/go",
            "Document",
            302,
            None,
            &[("Location", "http://169.254.169.254/latest/meta-data/")],
        );
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.failRequest" && c.params["requestId"] == "fetch-redir",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );

        // Benign public IP response continues cleanly.
        mock.inject_network_response("net-ok", "https://example.com/ok", "Document", "93.184.216.34", 443);
        mock.inject_fetch_response("fetch-ok", "https://example.com/ok", "Document", 200, Some("net-ok"), &[]);
        assert!(
            mock.wait_for_call(
                |c| c.method == "Fetch.continueResponse" && c.params["requestId"] == "fetch-ok",
                Duration::from_secs(2),
            )
            .await
            .is_some()
        );
        cdp.shutdown();
    }

    #[tokio::test]
    async fn crash_sets_is_closed_and_emits_browser_crashed_to_subscriber() {
        let mock = MockCdp::start().await;
        let locks = Arc::new(BrowserLockTable::default());
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));
        let cdp = CdpClient::connect(
            "b1".into(),
            mock.port(),
            mock.ws_path(),
            Viewport::default(),
            locks,
            Arc::new(PolicyContext::default),
            dns,
        )
        .await
        .unwrap();

        let (tx, mut rx) = mpsc::channel(4);
        let (_sub_id, _old, _meta) = cdp.attach_subscriber(tx).await.unwrap();
        assert!(!cdp.is_closed());

        mock.simulate_crash();
        let closed_ev = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(closed_ev, json!({"type": "closed", "reason": "browserCrashed"}));
        assert!(rx.recv().await.is_none());
        assert!(cdp.is_closed());
    }

    #[tokio::test]
    async fn frame_pacer_rolls_back_in_flight_seq_when_subscriber_queue_is_full() {
        let mock = MockCdp::start().await;
        let locks = Arc::new(BrowserLockTable::default());
        let dns: Arc<dyn DnsResolver> = Arc::new(StaticDns(vec!["93.184.216.34".parse().unwrap()]));
        let cdp = CdpClient::connect(
            "b1".into(),
            mock.port(),
            mock.ws_path(),
            Viewport::default(),
            locks,
            Arc::new(PolicyContext::default),
            dns,
        )
        .await
        .unwrap();

        let (tx, mut rx) = mpsc::channel(1);
        let (_sub_id, _old, _meta) = cdp.attach_subscriber(tx.clone()).await.unwrap();
        // Fill the 1-slot receiver queue so the next frame's try_send returns Full.
        tx.send(json!({"type": "meta", "filler": true})).await.unwrap();

        let jpg = tiny_jpeg(64, 64);
        mock.inject_screencast_frame(1, &jpg, 640, 480);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(cdp.shared.locked().pacer.in_flight_seq.is_none(), "in_flight_seq must roll back when queue is full");

        // Drain the filler and verify pacer flushes the rolled-back frame cleanly without ack deadlock.
        let filler = rx.recv().await.unwrap();
        assert_eq!(filler["filler"], true);
        let recovered = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(recovered["type"], "frame");
        let seq = recovered["seq"].as_u64().unwrap();
        assert!(cdp.ack_frame(seq));
        cdp.shutdown();
    }

    #[test]
    fn compress_jpeg_enforces_180_kib_ceiling_and_rejects_uncompressible_garbage() {
        let garbage = vec![0xaa_u8; MAX_FRAME_BYTES + 1024];
        assert!(compress_jpeg_to_cap(&garbage).is_none());

        // Construct a noisy large JPEG exceeding 180 KiB and ensure recompression brings it under cap.
        let mut seed = 1_u32;
        let noisy = image::RgbImage::from_fn(1280, 800, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = u8::try_from((seed >> 16) & 0xff).unwrap_or(0);
            let g = u8::try_from((seed >> 8) & 0xff).unwrap_or(0);
            let b = u8::try_from(seed & 0xff).unwrap_or(0);
            image::Rgb([r, g, b])
        });
        let mut raw = Vec::new();
        JpegEncoder::new_with_quality(&mut raw, 98).encode_image(&noisy).unwrap();
        if raw.len() > MAX_FRAME_BYTES {
            let compressed = compress_jpeg_to_cap(&raw).expect("noisy 1280x800 frame recompresses under 180 KiB");
            assert!(compressed.len() <= MAX_FRAME_BYTES);
        }
    }
}
