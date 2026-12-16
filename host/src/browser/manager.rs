//! Host-side Chromium lifecycle, per-bot profile isolation, process cap (2), idle reaper (10m), and stream ownership.

use super::cdp::{CdpClient, PageMeta, PolicyContextFn};
use super::lock::{self, BrowserLockState, BrowserLockTable};
use super::policy::{self, DnsResolver, PolicyContext, SystemDnsResolver};
use super::{BrowserError, BrowserInputEvent, NavAction, Viewport};
use crate::LockExt as _;
use crate::hub::Hub;
use futures::Stream;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

pub const MAX_CONCURRENT_BROWSERS: usize = 2;
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_mins(10);
pub const INPUT_RATE_LIMIT_PER_SEC: usize = 60;
const REAPER_INTERVAL: Duration = Duration::from_secs(30);
const DEVTOOLS_PORT_TIMEOUT: Duration = Duration::from_secs(10);
const START_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

pub type DevServerPortsFn = Arc<dyn Fn(&str) -> Vec<u16> + Send + Sync>;

/// Result of launching a browser backend (`DevToolsActivePort` parsed).
pub struct LaunchedBrowser {
    pub cdp_port: u16,
    pub ws_path: String,
    pub child: Option<Child>,
}

/// Abstracts Chromium binary discovery and process launch so tests can inject `MockCdp`.
pub trait BrowserLauncher: Send + Sync {
    fn available_binary(&self) -> Option<String>;

    fn launch<'a>(
        &'a self,
        bot_id: &'a str,
        profile_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<LaunchedBrowser, BrowserError>> + Send + 'a>>;
}

/// Production launcher that spawns host-side headless Chromium with isolated per-bot `--user-data-dir`.
#[derive(Debug, Default)]
pub struct SystemChromiumLauncher;

impl BrowserLauncher for SystemChromiumLauncher {
    fn available_binary(&self) -> Option<String> {
        detect_chromium_binary()
    }

    fn launch<'a>(
        &'a self,
        _bot_id: &'a str,
        profile_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<LaunchedBrowser, BrowserError>> + Send + 'a>> {
        Box::pin(async move {
            let bin = detect_chromium_binary()
                .ok_or_else(|| BrowserError::Unavailable("Chrome/Chromium binary was not found on this host".into()))?;
            let args = chromium_args(profile_dir);
            let mut child = Command::new(&bin)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| BrowserError::Unavailable(format!("failed to launch Chromium `{bin}`: {e}")))?;

            match read_devtools_active_port(profile_dir, &mut child).await {
                Ok((cdp_port, ws_path)) => Ok(LaunchedBrowser { cdp_port, ws_path, child: Some(child) }),
                Err(err) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    Err(err)
                }
            }
        })
    }
}

/// Validates path-free `bot_id` and returns `<CODYNC_HOME>/bots/<botId>/browser-profile`.
pub fn profile_dir(bot_id: &str) -> Result<PathBuf, BrowserError> {
    if bot_id.is_empty()
        || bot_id.len() > 64
        || bot_id == "."
        || bot_id.contains(['/', '\\', '\0'])
        || bot_id.contains("..")
    {
        return Err(BrowserError::BadRequest("invalid `botId`".into()));
    }
    Ok(crate::service::data_dir().join("bots").join(bot_id).join("browser-profile"))
}

/// Ensures the per-bot browser profile directory exists with restrictive permissions (`0700` on Unix)
/// and removes any stale `DevToolsActivePort`.
pub fn ensure_profile_dir(bot_id: &str) -> Result<PathBuf, BrowserError> {
    let dir = profile_dir(bot_id)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| BrowserError::Internal(format!("creating browser profile {}: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| BrowserError::Internal(format!("securing browser profile {}: {e}", dir.display())))?;
    }
    let active_port = dir.join("DevToolsActivePort");
    if active_port.exists() {
        let _ = std::fs::remove_file(&active_port);
    }
    Ok(dir)
}

/// Forced headless Chromium CLI arguments ensuring loopback-only CDP and isolated profile.
pub fn chromium_args(profile_dir: &Path) -> Vec<OsString> {
    let mut user_data_arg = OsString::from("--user-data-dir=");
    user_data_arg.push(profile_dir.as_os_str());
    vec![
        OsString::from("--headless=new"),
        OsString::from("--remote-debugging-address=127.0.0.1"),
        OsString::from("--remote-debugging-port=0"),
        OsString::from("--no-first-run"),
        OsString::from("--disable-extensions"),
        OsString::from("--disable-sync"),
        OsString::from("--password-store=basic"),
        user_data_arg,
    ]
}

/// Probes `CODYNC_CHROMIUM_BIN`, standard macOS/Linux/Windows installation paths, and `PATH`.
pub fn detect_chromium_binary() -> Option<String> {
    if let Ok(override_bin) = std::env::var("CODYNC_CHROMIUM_BIN") {
        let trimmed = override_bin.trim();
        if !trimmed.is_empty() && is_executable_file(Path::new(trimmed)) {
            return Some(trimmed.to_owned());
        }
        return None;
    }

    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ]
    } else if cfg!(target_os = "linux") {
        &[
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
            "/usr/local/bin/chromium",
        ]
    } else {
        &[
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ]
    };

    for candidate in candidates {
        if is_executable_file(Path::new(candidate)) {
            return Some((*candidate).to_owned());
        }
    }

    if let Some(path_env) = std::env::var_os("PATH") {
        let names = if cfg!(windows) {
            ["chrome.exe", "msedge.exe", "chromium.exe", "chromium-browser.exe"].as_slice()
        } else {
            ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome"].as_slice()
        };
        for dir in std::env::split_paths(&path_env) {
            for name in names {
                let path = dir.join(name);
                if is_executable_file(&path) {
                    return Some(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Polls `<profile_dir>/DevToolsActivePort` and parses `(port, ws_path)` strictly for loopback CDP.
pub async fn read_devtools_active_port(profile_dir: &Path, child: &mut Child) -> Result<(u16, String), BrowserError> {
    let port_file = profile_dir.join("DevToolsActivePort");
    let deadline = Instant::now() + DEVTOOLS_PORT_TIMEOUT;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(BrowserError::Unavailable(format!(
                "Chromium exited before writing DevToolsActivePort ({status})"
            )));
        }
        if let Ok(contents) = tokio::fs::read_to_string(&port_file).await
            && let Some(parsed) = parse_devtools_active_port(&contents)
        {
            return Ok(parsed);
        }
        if Instant::now() >= deadline {
            return Err(BrowserError::Unavailable("timed out waiting for Chromium DevToolsActivePort".into()));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn parse_devtools_active_port(contents: &str) -> Option<(u16, String)> {
    let mut lines = contents.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok().filter(|&p| p > 0)?;
    let ws_path = lines.next()?;
    if !ws_path.starts_with("/devtools/") {
        return None;
    }
    Some((port, ws_path.to_owned()))
}

struct BotBrowser {
    cdp: Arc<CdpClient>,
    child: tokio::sync::Mutex<Option<Child>>,
    last_activity: Mutex<Instant>,
}

impl BotBrowser {
    fn touch(&self) {
        *self.last_activity.locked() = Instant::now();
    }

    async fn terminate(&self, close_reason: &str) {
        self.cdp.close_subscriber_with_reason(close_reason);
        let _ = self.cdp.stop_screencast().await;
        self.cdp.shutdown();
        let mut child_guard = self.child.lock().await;
        if let Some(mut child) = child_guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

#[derive(Clone)]
enum BotBrowserSlot {
    Starting { owner_device_key: String },
    Running(Arc<BotBrowser>),
}

struct BrowserSession {
    session_id: String,
    bot_id: String,
    owner_device_key: String,
    viewport: Viewport,
    input_timestamps: VecDeque<Instant>,
}

impl BrowserSession {
    fn check_rate_limit(&mut self, now: Instant) -> Result<(), BrowserError> {
        let cutoff = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        while let Some(&front) = self.input_timestamps.front() {
            if front < cutoff {
                self.input_timestamps.pop_front();
            } else {
                break;
            }
        }
        if self.input_timestamps.len() >= INPUT_RATE_LIMIT_PER_SEC {
            return Err(BrowserError::RateLimited("browser input rate limit (60 req/s) exceeded".into()));
        }
        self.input_timestamps.push_back(now);
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStatusResult {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    pub running: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionResult {
    pub session_id: String,
    pub url: String,
    pub title: String,
    pub state: String,
    pub viewport: Viewport,
}

/// Live screencast & page metadata stream bound to one browser session. Dropping stops CDP screencast at once.
pub struct BrowserStream {
    initial: Option<Value>,
    rx: mpsc::Receiver<Value>,
    subscriber_id: u64,
    cdp: Arc<CdpClient>,
    finished: bool,
}

impl Stream for BrowserStream {
    type Item = Value;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(ev) = self.initial.take() {
            return Poll::Ready(Some(ev));
        }
        if self.finished {
            return Poll::Ready(None);
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(ev)) => {
                if ev.get("type").and_then(Value::as_str) == Some("closed") {
                    self.finished = true;
                }
                Poll::Ready(Some(ev))
            }
            Poll::Ready(None) => {
                self.finished = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for BrowserStream {
    fn drop(&mut self) {
        if self.cdp.detach_subscriber(self.subscriber_id)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let cdp = Arc::clone(&self.cdp);
            handle.spawn(async move {
                let _ = cdp.stop_screencast().await;
            });
        }
    }
}

/// Manages per-bot Chromium instances, CDP connections, sessions, SSRF policy contexts, and takeover locks.
pub struct BrowserManager {
    host_api_port: u16,
    idle_timeout: Duration,
    launcher: Mutex<Arc<dyn BrowserLauncher>>,
    resolver: Mutex<Arc<dyn DnsResolver>>,
    dev_server_ports: DevServerPortsFn,
    locks: Arc<BrowserLockTable>,
    slots: Mutex<HashMap<String, BotBrowserSlot>>,
    sessions: Mutex<HashMap<String, BrowserSession>>,
    slot_notify: Notify,
    stopping: AtomicBool,
    reaper_task: Mutex<Option<JoinHandle<()>>>,
}

impl BrowserManager {
    pub fn new(host_api_port: u16, dev_server_ports: DevServerPortsFn) -> Arc<Self> {
        Self::with_deps(
            host_api_port,
            DEFAULT_IDLE_TIMEOUT,
            Arc::new(SystemChromiumLauncher),
            Arc::new(SystemDnsResolver),
            dev_server_ports,
        )
    }

    pub fn with_deps(
        host_api_port: u16,
        idle_timeout: Duration,
        launcher: Arc<dyn BrowserLauncher>,
        resolver: Arc<dyn DnsResolver>,
        dev_server_ports: DevServerPortsFn,
    ) -> Arc<Self> {
        Arc::new(Self {
            host_api_port,
            idle_timeout,
            launcher: Mutex::new(launcher),
            resolver: Mutex::new(resolver),
            dev_server_ports,
            locks: Arc::new(BrowserLockTable::default()),
            slots: Mutex::default(),
            sessions: Mutex::default(),
            slot_notify: Notify::new(),
            stopping: AtomicBool::new(false),
            reaper_task: Mutex::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_test_deps(&self, launcher: Arc<dyn BrowserLauncher>, resolver: Arc<dyn DnsResolver>) {
        *self.launcher.locked() = launcher;
        *self.resolver.locked() = resolver;
    }

    fn launcher(&self) -> Arc<dyn BrowserLauncher> {
        Arc::clone(&self.launcher.locked())
    }

    fn resolver(&self) -> Arc<dyn DnsResolver> {
        Arc::clone(&self.resolver.locked())
    }

    pub fn start_reaper(self: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let mut guard = self.reaper_task.locked();
        if guard.is_some() || self.stopping.load(Ordering::Acquire) {
            return;
        }
        let mgr = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(REAPER_INTERVAL);
            interval.tick().await;
            loop {
                interval.tick().await;
                if mgr.stopping.load(Ordering::Acquire) {
                    break;
                }
                mgr.reap_idle(Instant::now()).await;
            }
        });
        *guard = Some(handle);
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "wired by upcoming bot browser MCP tool phase"))]
    pub fn lock_state(&self, bot_id: &str) -> BrowserLockState {
        self.locks.state(bot_id)
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "wired by upcoming bot browser MCP tool phase"))]
    pub fn acquire_bot_turn(&self, bot_id: &str, turn_id: &str) -> Result<(), BrowserError> {
        self.locks.acquire_bot(bot_id, turn_id)
    }

    pub fn release_bot_turn(&self, bot_id: &str) {
        self.locks.release_bot(bot_id, None);
    }

    pub fn policy_context_for(&self, bot_id: &str) -> PolicyContext {
        let cdp_ports = self
            .slots
            .locked()
            .values()
            .filter_map(|slot| match slot {
                BotBrowserSlot::Running(b) if !b.cdp.is_closed() => Some(b.cdp.cdp_port()),
                BotBrowserSlot::Running(_) | BotBrowserSlot::Starting { .. } => None,
            })
            .collect();
        PolicyContext {
            host_api_port: self.host_api_port,
            cdp_ports,
            allowed_dev_server_ports: (self.dev_server_ports)(bot_id),
        }
    }

    /// Returns `browserStatus { botId }`.
    pub fn status(&self, bot_id: &str, caller_key: &str) -> BrowserStatusResult {
        self.reap_dead_browsers();
        let binary = self.launcher().available_binary();
        let available = binary.is_some();
        let running_browser = self.running_browser(bot_id);
        let state = self.locks.state(bot_id).as_wire().to_owned();
        let session_id = {
            let guard = self.sessions.locked();
            guard
                .values()
                .find(|s| s.bot_id == bot_id && s.owner_device_key == caller_key)
                .map(|s| s.session_id.clone())
        };
        let (running, url, title) = match running_browser {
            Some(b) => {
                let meta = b.cdp.meta();
                (true, Some(meta.url), Some(meta.title))
            }
            None => (false, None, None),
        };
        BrowserStatusResult { available, binary, running, state, session_id, url, title }
    }

    /// Opens or reuses a session for `(bot_id, owner_device_key)`.
    pub async fn open_session(
        self: &Arc<Self>,
        bot_id: &str,
        owner_device_key: &str,
        url: Option<&str>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<OpenSessionResult, BrowserError> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(BrowserError::Unavailable("host is shutting down".into()));
        }
        let requested_viewport = Viewport::validate(width, height)?;
        self.reap_dead_browsers();
        self.ensure_device_may_open(bot_id, owner_device_key)?;

        if let Some(target_url) = url {
            let ctx = self.policy_context_for(bot_id);
            let resolver = self.resolver();
            policy::validate_url(target_url, &ctx, true, resolver.as_ref()).await?;
        }

        // Reuse existing session owned by the same device for this bot if its browser is alive.
        let existing_sid = {
            let guard = self.sessions.locked();
            guard
                .values()
                .find(|s| s.bot_id == bot_id && s.owner_device_key == owner_device_key)
                .map(|s| (s.session_id.clone(), s.viewport))
        };

        if let Some((ref sid, prev_vp)) = existing_sid
            && let Some(browser) = self.running_browser(bot_id)
        {
            if let Some(target_url) = url {
                self.locks.check_human_action_allowed(bot_id, sid, owner_device_key)?;
                browser.cdp.navigate(target_url).await?;
            }
            if (width.is_some() || height.is_some()) && requested_viewport != prev_vp {
                self.locks.check_human_action_allowed(bot_id, sid, owner_device_key)?;
                browser.cdp.set_viewport(requested_viewport).await?;
                if let Some(sess) = self.sessions.locked().get_mut(sid) {
                    sess.viewport = requested_viewport;
                }
            }
            browser.touch();
            let meta = browser.cdp.meta();
            let vp = self.sessions.locked().get(sid).map_or(prev_vp, |s| s.viewport);
            return Ok(OpenSessionResult {
                session_id: sid.clone(),
                url: meta.url,
                title: meta.title,
                state: self.locks.state(bot_id).as_wire().to_owned(),
                viewport: vp,
            });
        } else if let Some((stale_sid, _)) = existing_sid {
            self.sessions.locked().remove(&stale_sid);
            self.locks.clear_for_session(bot_id, &stale_sid);
        }

        let browser = self.ensure_browser(bot_id, owner_device_key, requested_viewport).await?;
        if self.stopping.load(Ordering::Acquire) {
            return Err(BrowserError::Unavailable("host is shutting down".into()));
        }
        if let BrowserLockState::HumanTakeover { device_key, .. } = self.locks.state(bot_id)
            && device_key != owner_device_key
        {
            return Err(BrowserError::Forbidden("another device currently holds takeover of this browser".into()));
        }

        let (session_id, inserted_new) = {
            let mut guard = self.sessions.locked();
            if guard.values().any(|s| s.bot_id == bot_id && s.owner_device_key != owner_device_key) {
                return Err(BrowserError::Forbidden(
                    "another device currently holds an active browser session for this bot".into(),
                ));
            }
            if let Some(existing) =
                guard.values().find(|s| s.bot_id == bot_id && s.owner_device_key == owner_device_key)
            {
                (existing.session_id.clone(), false)
            } else {
                let sid = uuid::Uuid::new_v4().to_string();
                guard.insert(
                    sid.clone(),
                    BrowserSession {
                        session_id: sid.clone(),
                        bot_id: bot_id.to_owned(),
                        owner_device_key: owner_device_key.to_owned(),
                        viewport: requested_viewport,
                        input_timestamps: VecDeque::new(),
                    },
                );
                (sid, true)
            }
        };

        if let Some(target_url) = url {
            if let Err(err) = self.locks.check_human_action_allowed(bot_id, &session_id, owner_device_key) {
                if inserted_new {
                    self.sessions.locked().remove(&session_id);
                }
                return Err(err);
            }
            if let Err(err) = browser.cdp.navigate(target_url).await {
                if inserted_new {
                    self.sessions.locked().remove(&session_id);
                }
                return Err(err);
            }
        }
        if (width.is_some() || height.is_some()) && browser.cdp.viewport() != requested_viewport {
            if let Err(err) = self.locks.check_human_action_allowed(bot_id, &session_id, owner_device_key) {
                if inserted_new {
                    self.sessions.locked().remove(&session_id);
                }
                return Err(err);
            }
            if let Err(err) = browser.cdp.set_viewport(requested_viewport).await {
                if inserted_new {
                    self.sessions.locked().remove(&session_id);
                }
                return Err(err);
            }
            if let Some(sess) = self.sessions.locked().get_mut(&session_id) {
                sess.viewport = requested_viewport;
            }
        } else if browser.cdp.viewport() != requested_viewport
            && self.locks.check_human_action_allowed(bot_id, &session_id, owner_device_key).is_ok()
        {
            let _ = browser.cdp.set_viewport(requested_viewport).await;
        }
        let actual_vp = browser.cdp.viewport();
        if let Some(sess) = self.sessions.locked().get_mut(&session_id) {
            sess.viewport = actual_vp;
        }
        browser.touch();
        let meta = browser.cdp.meta();
        Ok(OpenSessionResult {
            session_id,
            url: meta.url,
            title: meta.title,
            state: self.locks.state(bot_id).as_wire().to_owned(),
            viewport: actual_vp,
        })
    }

    pub async fn navigate(
        &self,
        session_id: &str,
        caller_key: &str,
        url: Option<&str>,
        action: Option<NavAction>,
    ) -> Result<PageMeta, BrowserError> {
        let (bot_id, browser) = self.resolve_owned_session(session_id, caller_key)?;
        self.locks.check_human_action_allowed(&bot_id, session_id, caller_key)?;
        let meta = match (url, action) {
            (Some(u), None) => {
                let ctx = self.policy_context_for(&bot_id);
                let resolver = self.resolver();
                policy::validate_url(u, &ctx, true, resolver.as_ref()).await?;
                browser.cdp.navigate(u).await?
            }
            (None, Some(act)) => browser.cdp.history_action(act).await?,
            _ => {
                return Err(BrowserError::BadRequest("specify exactly one of `url` or `action`".into()));
            }
        };
        browser.touch();
        Ok(meta)
    }

    pub async fn input(
        &self,
        session_id: &str,
        caller_key: &str,
        event: BrowserInputEvent,
    ) -> Result<(), BrowserError> {
        let (bot_id, viewport) = {
            let mut guard = self.sessions.locked();
            let sess =
                guard.get_mut(session_id).ok_or_else(|| BrowserError::NotFound("unknown browser session".into()))?;
            if sess.owner_device_key != caller_key {
                return Err(BrowserError::Forbidden("browser session belongs to another device".into()));
            }
            sess.check_rate_limit(Instant::now())?;
            (sess.bot_id.clone(), sess.viewport)
        };
        event.validate(viewport)?;
        self.locks.check_human_action_allowed(&bot_id, session_id, caller_key)?;
        let browser = self
            .running_browser(&bot_id)
            .ok_or_else(|| BrowserError::Unavailable("browser process is not running".into()))?;
        browser.cdp.dispatch_input(&event).await?;
        browser.touch();
        Ok(())
    }

    pub async fn resize(
        &self,
        session_id: &str,
        caller_key: &str,
        width: u32,
        height: u32,
    ) -> Result<Viewport, BrowserError> {
        let viewport = Viewport::require(width, height)?;
        let (bot_id, browser) = self.resolve_owned_session(session_id, caller_key)?;
        self.locks.check_human_action_allowed(&bot_id, session_id, caller_key)?;
        browser.cdp.set_viewport(viewport).await?;
        if let Some(sess) = self.sessions.locked().get_mut(session_id) {
            sess.viewport = viewport;
        }
        browser.touch();
        Ok(viewport)
    }

    pub fn frame_ack(&self, session_id: &str, caller_key: &str, seq: u64) -> Result<(), BrowserError> {
        let (bot_id, browser) = self.resolve_owned_session(session_id, caller_key)?;
        let _ = bot_id;
        browser.cdp.ack_frame(seq);
        browser.touch();
        Ok(())
    }

    pub async fn takeover(
        &self,
        hub: Option<&Arc<Hub>>,
        bot_id: &str,
        session_id: &str,
        caller_key: &str,
        on: bool,
        resume_bot: bool,
    ) -> Result<String, BrowserError> {
        let (session_bot, browser) = self.resolve_owned_session(session_id, caller_key)?;
        if session_bot != bot_id {
            return Err(BrowserError::BadRequest("`sessionId` does not belong to `botId`".into()));
        }
        browser.touch();
        if on {
            let next = self.locks.enter_takeover(bot_id, session_id, caller_key)?;
            browser.cdp.emit_meta_to_subscriber();
            return Ok(next.as_wire().to_owned());
        }

        let was_active = self.locks.exit_takeover(bot_id, session_id, caller_key)?;
        if resume_bot {
            browser.cdp.close_subscriber_with_reason("takeoverEnded");
            let _ = browser.cdp.stop_screencast().await;
            if was_active && let Some(hub) = hub {
                let current_url = browser.cdp.meta().url;
                lock::resume_bot_after_takeover(hub, bot_id, session_id, Some(&current_url))
                    .map_err(|e| BrowserError::Internal(format!("failed to resume bot after takeover: {e}")))?;
            }
        } else {
            browser.cdp.emit_meta_to_subscriber();
        }
        Ok(self.locks.state(bot_id).as_wire().to_owned())
    }

    pub async fn close(&self, session_id: &str, caller_key: &str, stop_browser: bool) -> Result<(), BrowserError> {
        let (bot_id, browser) = self.resolve_owned_session(session_id, caller_key)?;
        self.locks.check_human_action_allowed(&bot_id, session_id, caller_key)?;
        {
            let mut guard = self.sessions.locked();
            let target =
                guard.get(session_id).ok_or_else(|| BrowserError::NotFound("unknown browser session".into()))?;
            if target.owner_device_key != caller_key {
                return Err(BrowserError::Forbidden("browser session belongs to another device".into()));
            }
            if let Some(other) = guard.values().find(|s| s.bot_id == bot_id && s.session_id != session_id) {
                if other.owner_device_key != caller_key {
                    return Err(BrowserError::Forbidden(
                        "cannot close browser while another device holds an active session".into(),
                    ));
                }
                return Err(BrowserError::Conflict("cannot close browser while another session is active".into()));
            }
            guard.remove(session_id);
        }
        self.locks.clear_for_session(&bot_id, session_id);

        if stop_browser {
            let removed = {
                let mut guard = self.slots.locked();
                match guard.get(&bot_id) {
                    Some(BotBrowserSlot::Running(b)) if Arc::ptr_eq(b, &browser) => guard.remove(&bot_id),
                    _ => None,
                }
            };
            self.locks.clear_bot(&bot_id);
            self.drop_bot_sessions(&bot_id);
            if let Some(BotBrowserSlot::Running(b)) = removed {
                b.terminate("browserStopped").await;
            }
            self.slot_notify.notify_waiters();
        } else {
            browser.cdp.close_subscriber_with_reason("closed");
            let _ = browser.cdp.stop_screencast().await;
            browser.touch();
        }
        Ok(())
    }

    pub async fn subscribe(&self, session_id: &str, caller_key: &str) -> Result<BrowserStream, BrowserError> {
        let (bot_id, browser) = self.resolve_owned_session(session_id, caller_key)?;
        if let BrowserLockState::HumanTakeover { session_id: active_sid, device_key: active_dk } =
            self.locks.state(&bot_id)
            && (active_sid != session_id || active_dk != caller_key)
        {
            if active_dk != caller_key {
                return Err(BrowserError::Forbidden("another device holds takeover of this browser".into()));
            }
            return Err(BrowserError::Conflict("another session holds takeover of this browser".into()));
        }
        let (tx, rx) = mpsc::channel(32);
        let (subscriber_id, old_tx, meta_ev) = browser.cdp.attach_subscriber(tx).await?;
        if let Some(prev) = old_tx {
            let _ = prev.try_send(json!({"type": "closed", "reason": "replaced"}));
        }
        browser.touch();
        Ok(BrowserStream { initial: Some(meta_ev), rx, subscriber_id, cdp: Arc::clone(&browser.cdp), finished: false })
    }

    /// Drops all browser sessions and `HumanTakeover` locks held by `device_key`, stopping active screencasts.
    pub fn revoke_device_sessions(&self, device_key: &str) {
        if device_key == "local" {
            return;
        }
        let mut affected_bots: Vec<String> = {
            let mut sessions = self.sessions.locked();
            let bots: Vec<String> =
                sessions.values().filter(|s| s.owner_device_key == device_key).map(|s| s.bot_id.clone()).collect();
            sessions.retain(|_, s| s.owner_device_key != device_key);
            bots
        };
        affected_bots.extend(self.locks.release_takeover_for_device(device_key));
        affected_bots.sort();
        affected_bots.dedup();
        if affected_bots.is_empty() {
            return;
        }
        let browsers: Vec<Arc<BotBrowser>> = {
            let slots = self.slots.locked();
            affected_bots
                .iter()
                .filter_map(|bot_id| match slots.get(bot_id) {
                    Some(BotBrowserSlot::Running(b)) => Some(Arc::clone(b)),
                    _ => None,
                })
                .collect()
        };
        for browser in browsers {
            browser.cdp.close_subscriber_with_reason("revoked");
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = browser.cdp.stop_screencast().await;
                });
            }
        }
    }

    /// Re-evaluates all devices holding browser sessions or takeover locks and revokes any that fail `is_allowed`.
    pub fn revoke_unauthorized_devices(&self, is_allowed: impl Fn(&str) -> bool) {
        let mut keys: Vec<String> = self.sessions.locked().values().map(|s| s.owner_device_key.clone()).collect();
        keys.extend(self.locks.takeover_device_keys());
        keys.retain(|k| k != "local");
        keys.sort();
        keys.dedup();
        for key in keys {
            if !is_allowed(&key) {
                self.revoke_device_sessions(&key);
            }
        }
    }

    /// Immediately stops and removes any isolated browser process, sessions, and takeover lock for a deleted bot.
    pub fn forget_bot(&self, bot_id: &str) {
        let removed = self.slots.locked().remove(bot_id);
        self.drop_bot_sessions(bot_id);
        self.locks.clear_bot(bot_id);
        self.slot_notify.notify_waiters();
        if let Some(BotBrowserSlot::Running(browser)) = removed {
            browser.cdp.close_subscriber_with_reason("botDeleted");
            if let Ok(mut child_guard) = browser.child.try_lock()
                && let Some(child) = child_guard.as_mut()
            {
                let _ = child.start_kill();
            }
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    browser.terminate("botDeleted").await;
                });
            } else {
                browser.cdp.shutdown();
            }
        }
    }

    /// Reaps any crashed browser unconditionally and any `Idle` browser whose `last_activity` exceeds `idle_timeout`.
    pub async fn reap_idle(&self, now: Instant) {
        let expired: Vec<(String, Arc<BotBrowser>, &'static str)> = {
            let mut slots = self.slots.locked();
            let candidates: Vec<(String, &'static str)> = slots
                .iter()
                .filter_map(|(bot_id, slot)| {
                    let BotBrowserSlot::Running(b) = slot else { return None };
                    if b.cdp.is_closed() {
                        return Some((bot_id.clone(), "browserCrashed"));
                    }
                    if self.locks.state(bot_id) != BrowserLockState::Idle {
                        return None;
                    }
                    let last = *b.last_activity.locked();
                    (now.saturating_duration_since(last) >= self.idle_timeout).then(|| (bot_id.clone(), "idleTimeout"))
                })
                .collect();
            candidates
                .into_iter()
                .filter_map(|(bot_id, reason)| match slots.remove(&bot_id) {
                    Some(BotBrowserSlot::Running(b)) => Some((bot_id, b, reason)),
                    _ => None,
                })
                .collect()
        };

        for (bot_id, browser, reason) in expired {
            tracing::info!(bot = %bot_id, reason, "reaping isolated browser process");
            self.drop_bot_sessions(&bot_id);
            self.locks.clear_bot(&bot_id);
            browser.terminate(reason).await;
            self.slot_notify.notify_waiters();
        }
    }

    /// Stops the idle reaper and terminates all running Chromium child processes.
    pub async fn shutdown(&self) {
        if let Some(handle) = self.reaper_task.locked().take() {
            handle.abort();
        }
        let browsers: Vec<(String, Arc<BotBrowser>)> = {
            let mut slots = self.slots.locked();
            self.stopping.store(true, Ordering::Release);
            slots
                .drain()
                .filter_map(|(bot_id, slot)| match slot {
                    BotBrowserSlot::Running(b) => Some((bot_id, b)),
                    BotBrowserSlot::Starting { .. } => None,
                })
                .collect()
        };
        self.sessions.locked().clear();
        self.slot_notify.notify_waiters();
        for (bot_id, browser) in browsers {
            self.locks.clear_bot(&bot_id);
            browser.terminate("hostShutdown").await;
        }
    }

    fn reap_dead_browsers(&self) {
        let dead: Vec<(String, Arc<BotBrowser>)> = {
            let mut slots = self.slots.locked();
            let dead_ids: Vec<String> = slots
                .iter()
                .filter_map(|(id, slot)| match slot {
                    BotBrowserSlot::Running(b) if b.cdp.is_closed() => Some(id.clone()),
                    _ => None,
                })
                .collect();
            dead_ids
                .into_iter()
                .filter_map(|id| match slots.remove(&id) {
                    Some(BotBrowserSlot::Running(b)) => Some((id, b)),
                    _ => None,
                })
                .collect()
        };
        if dead.is_empty() {
            return;
        }
        for (bot_id, browser) in dead {
            self.drop_bot_sessions(&bot_id);
            self.locks.clear_bot(&bot_id);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    browser.terminate("browserCrashed").await;
                });
            } else {
                browser.cdp.shutdown();
            }
        }
        self.slot_notify.notify_waiters();
    }

    fn ensure_device_may_open(&self, bot_id: &str, owner_device_key: &str) -> Result<(), BrowserError> {
        if let BrowserLockState::HumanTakeover { device_key, .. } = self.locks.state(bot_id)
            && device_key != owner_device_key
        {
            return Err(BrowserError::Forbidden("another device currently holds takeover of this browser".into()));
        }
        if self.sessions.locked().values().any(|s| s.bot_id == bot_id && s.owner_device_key != owner_device_key) {
            return Err(BrowserError::Forbidden(
                "another device currently holds an active browser session for this bot".into(),
            ));
        }
        if matches!(
            self.slots.locked().get(bot_id),
            Some(BotBrowserSlot::Starting { owner_device_key: starter }) if starter != owner_device_key
        ) {
            return Err(BrowserError::Forbidden(
                "another device is currently opening a browser session for this bot".into(),
            ));
        }
        Ok(())
    }

    fn running_browser(&self, bot_id: &str) -> Option<Arc<BotBrowser>> {
        let guard = self.slots.locked();
        match guard.get(bot_id) {
            Some(BotBrowserSlot::Running(b)) if !b.cdp.is_closed() => Some(Arc::clone(b)),
            _ => None,
        }
    }

    fn resolve_owned_session(
        &self,
        session_id: &str,
        caller_key: &str,
    ) -> Result<(String, Arc<BotBrowser>), BrowserError> {
        let (bot_id, owner) = {
            let guard = self.sessions.locked();
            let sess = guard.get(session_id).ok_or_else(|| BrowserError::NotFound("unknown browser session".into()))?;
            (sess.bot_id.clone(), sess.owner_device_key.clone())
        };
        if owner != caller_key {
            return Err(BrowserError::Forbidden("browser session belongs to another device".into()));
        }
        let browser = self
            .running_browser(&bot_id)
            .ok_or_else(|| BrowserError::Unavailable("browser process is not running".into()))?;
        Ok((bot_id, browser))
    }

    fn drop_bot_sessions(&self, bot_id: &str) {
        self.sessions.locked().retain(|_, s| s.bot_id != bot_id);
    }

    async fn ensure_browser(
        self: &Arc<Self>,
        bot_id: &str,
        owner_device_key: &str,
        viewport: Viewport,
    ) -> Result<Arc<BotBrowser>, BrowserError> {
        enum Action {
            Ready(Arc<BotBrowser>),
            Wait,
            Start,
        }
        let deadline = Instant::now() + START_WAIT_TIMEOUT;
        loop {
            self.reap_dead_browsers();
            let action = {
                let mut slots = self.slots.locked();
                if self.stopping.load(Ordering::Acquire) {
                    return Err(BrowserError::Unavailable("host is shutting down".into()));
                }
                match slots.get(bot_id) {
                    Some(BotBrowserSlot::Running(b)) if !b.cdp.is_closed() => Action::Ready(Arc::clone(b)),
                    Some(BotBrowserSlot::Running(_)) => {
                        slots.remove(bot_id);
                        if slots.len() >= MAX_CONCURRENT_BROWSERS {
                            return Err(BrowserError::Conflict(format!(
                                "maximum concurrent browsers ({MAX_CONCURRENT_BROWSERS}) reached; close another bot's browser first"
                            )));
                        }
                        slots.insert(
                            bot_id.to_owned(),
                            BotBrowserSlot::Starting { owner_device_key: owner_device_key.to_owned() },
                        );
                        Action::Start
                    }
                    Some(BotBrowserSlot::Starting { owner_device_key: starter }) => {
                        if starter != owner_device_key {
                            return Err(BrowserError::Forbidden(
                                "another device is currently opening a browser session for this bot".into(),
                            ));
                        }
                        Action::Wait
                    }
                    None => {
                        if slots.len() >= MAX_CONCURRENT_BROWSERS {
                            return Err(BrowserError::Conflict(format!(
                                "maximum concurrent browsers ({MAX_CONCURRENT_BROWSERS}) reached; close another bot's browser first"
                            )));
                        }
                        slots.insert(
                            bot_id.to_owned(),
                            BotBrowserSlot::Starting { owner_device_key: owner_device_key.to_owned() },
                        );
                        Action::Start
                    }
                }
            };

            match action {
                Action::Ready(b) => return Ok(b),
                Action::Wait => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(BrowserError::Unavailable("timed out waiting for browser startup".into()));
                    }
                    let _ = tokio::time::timeout(rem, self.slot_notify.notified()).await;
                }
                Action::Start => {
                    return self.launch_and_register(bot_id, viewport).await;
                }
            }
        }
    }

    async fn launch_and_register(
        self: &Arc<Self>,
        bot_id: &str,
        viewport: Viewport,
    ) -> Result<Arc<BotBrowser>, BrowserError> {
        // Ensure `Starting` slot is cleaned up even if cancelled/errored.
        struct SlotGuard<'a> {
            mgr: &'a BrowserManager,
            bot_id: &'a str,
            armed: bool,
        }
        impl Drop for SlotGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut slots = self.mgr.slots.locked();
                    if matches!(slots.get(self.bot_id), Some(BotBrowserSlot::Starting { .. })) {
                        slots.remove(self.bot_id);
                    }
                    self.mgr.slot_notify.notify_waiters();
                }
            }
        }

        let mut guard = SlotGuard { mgr: self, bot_id, armed: true };
        let profile = ensure_profile_dir(bot_id)?;
        let launcher = self.launcher();
        let launched = launcher.launch(bot_id, &profile).await?;
        let still_starting = !self.stopping.load(Ordering::Acquire)
            && matches!(self.slots.locked().get(bot_id), Some(BotBrowserSlot::Starting { .. }));
        if !still_starting {
            if let Some(mut child) = launched.child {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            return Err(BrowserError::Unavailable("host is shutting down".into()));
        }

        let mgr_weak = Arc::downgrade(self);
        let bot_owned = bot_id.to_owned();
        let policy_fn: PolicyContextFn = Arc::new(move || {
            mgr_weak.upgrade().map_or_else(PolicyContext::default, |m| m.policy_context_for(&bot_owned))
        });

        let cdp = match CdpClient::connect(
            bot_id.to_owned(),
            launched.cdp_port,
            &launched.ws_path,
            viewport,
            Arc::clone(&self.locks),
            policy_fn,
            self.resolver(),
        )
        .await
        {
            Ok(c) => c,
            Err(err) => {
                if let Some(mut child) = launched.child {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                return Err(err);
            }
        };

        let browser = Arc::new(BotBrowser {
            cdp,
            child: tokio::sync::Mutex::new(launched.child),
            last_activity: Mutex::new(Instant::now()),
        });

        let registered = {
            let mut slots = self.slots.locked();
            if !self.stopping.load(Ordering::Acquire)
                && matches!(slots.get(bot_id), Some(BotBrowserSlot::Starting { .. }))
            {
                slots.insert(bot_id.to_owned(), BotBrowserSlot::Running(Arc::clone(&browser)));
                true
            } else {
                false
            }
        };
        if !registered {
            guard.armed = false;
            browser.terminate("hostShutdown").await;
            self.slot_notify.notify_waiters();
            return Err(BrowserError::Unavailable("host is shutting down".into()));
        }
        guard.armed = false;
        self.slot_notify.notify_waiters();
        Ok(browser)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::cdp::mock_cdp::MockCdp;
    use std::net::IpAddr;

    struct MockLauncher {
        mocks: Mutex<HashMap<String, Arc<MockCdp>>>,
    }

    impl MockLauncher {
        fn new() -> Arc<Self> {
            Arc::new(Self { mocks: Mutex::default() })
        }

        fn mock_for(&self, bot_id: &str) -> Option<Arc<MockCdp>> {
            self.mocks.locked().get(bot_id).cloned()
        }
    }

    impl BrowserLauncher for MockLauncher {
        fn available_binary(&self) -> Option<String> {
            Some("/mock/chromium".to_owned())
        }

        fn launch<'a>(
            &'a self,
            bot_id: &'a str,
            _profile_dir: &'a Path,
        ) -> Pin<Box<dyn Future<Output = Result<LaunchedBrowser, BrowserError>> + Send + 'a>> {
            let bot = bot_id.to_owned();
            Box::pin(async move {
                let mock = MockCdp::start().await;
                let port = mock.port();
                let ws_path = mock.ws_path().to_owned();
                self.mocks.locked().insert(bot, mock);
                Ok(LaunchedBrowser { cdp_port: port, ws_path, child: None })
            })
        }
    }

    struct PublicDns;
    impl DnsResolver for PublicDns {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, BrowserError>> + Send + 'a>> {
            Box::pin(async move { Ok(vec!["93.184.216.34".parse().unwrap()]) })
        }
    }

    #[test]
    fn forced_chromium_args_and_devtools_active_port_parsing() {
        let p = Path::new("/tmp/test-profile");
        let args: Vec<String> = chromium_args(p).into_iter().map(|s| s.to_string_lossy().into_owned()).collect();
        for required in [
            "--headless=new",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--disable-extensions",
            "--disable-sync",
            "--password-store=basic",
            "--user-data-dir=/tmp/test-profile",
        ] {
            assert!(args.iter().any(|a| a == required), "missing forced flag {required}: {args:?}");
        }
        assert_eq!(
            parse_devtools_active_port("49152\n/devtools/browser/abc-123\n"),
            Some((49152, "/devtools/browser/abc-123".to_owned()))
        );
        assert_eq!(parse_devtools_active_port("0\n/devtools/browser/abc\n"), None);
        assert_eq!(parse_devtools_active_port("49152\n/evil/path\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn per_bot_profile_directory_has_0700_permissions_and_rejects_traversal() {
        use std::os::unix::fs::PermissionsExt as _;

        assert!(profile_dir("../evil").is_err());
        assert!(profile_dir("a/b").is_err());
        assert!(profile_dir(".").is_err());
        let id = format!("bot-{}", uuid::Uuid::new_v4());
        let dir = ensure_profile_dir(&id).unwrap();
        assert!(dir.ends_with(format!("bots/{id}/browser-profile")));
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[tokio::test]
    async fn enforces_max_two_browsers_idle_reaper_and_takeover_keeps_alive() {
        let launcher = MockLauncher::new();
        let mgr = BrowserManager::with_deps(
            19222,
            Duration::from_mins(10),
            launcher.clone(),
            Arc::new(PublicDns),
            Arc::new(|_| vec![]),
        );

        let s1 = mgr.open_session("b1", "local", None, None, None).await.unwrap();
        let s2 = mgr.open_session("b2", "local", None, None, None).await.unwrap();
        // Third concurrent bot browser is rejected by the 2-process host limit.
        let err = mgr.open_session("b3", "local", None, None, None).await.unwrap_err();
        assert!(matches!(err, BrowserError::Conflict(_)));

        // Reusing same bot + same owner reuses the existing session without hitting the cap.
        let s1_again = mgr.open_session("b1", "local", None, None, None).await.unwrap();
        assert_eq!(s1_again.session_id, s1.session_id);

        // Takeover protects b1 from idle reaping even after 10 minutes, while idle b2 is reaped.
        mgr.takeover(None, "b1", &s1.session_id, "local", true, false).await.unwrap();
        let future = Instant::now() + Duration::from_secs(601);
        mgr.reap_idle(future).await;

        assert!(mgr.status("b1", "local").running, "takeover keeps b1 alive past idle timeout");
        assert!(!mgr.status("b2", "local").running, "idle b2 must be reaped after 10 min");

        // Now b3 can open because b2's slot was reclaimed.
        let s3 = mgr.open_session("b3", "local", None, None, None).await.unwrap();
        assert!(mgr.status("b3", "local").running);

        // End takeover on b1 without closing, then close s2/s3 and reap b1.
        mgr.takeover(None, "b1", &s1.session_id, "local", false, false).await.unwrap();
        mgr.close(&s3.session_id, "local", true).await.unwrap();
        assert!(!mgr.status("b3", "local").running);
        assert!(launcher.mock_for("b1").is_some());

        mgr.reap_idle(Instant::now() + Duration::from_secs(601)).await;
        assert!(!mgr.status("b1", "local").running);

        // Clean close on idle b2 was already reaped (404).
        assert!(matches!(mgr.close(&s2.session_id, "local", false).await, Err(BrowserError::NotFound(_))));
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn blocks_cross_device_open_and_close_hijack() {
        let launcher = MockLauncher::new();
        let mgr = BrowserManager::with_deps(
            19222,
            Duration::from_mins(10),
            launcher,
            Arc::new(PublicDns),
            Arc::new(|_| vec![]),
        );

        let opened_a =
            mgr.open_session("b1", "dev-a", Some("https://example.com"), Some(800), Some(600)).await.unwrap();
        mgr.takeover(None, "b1", &opened_a.session_id, "dev-a", true, false).await.unwrap();

        // Another device cannot open a parallel session, leak URL/title, resize, or close dev-a's browser.
        assert!(matches!(
            mgr.open_session("b1", "dev-b", None, Some(640), Some(480)).await,
            Err(BrowserError::Forbidden(_))
        ));
        assert!(matches!(mgr.close(&opened_a.session_id, "dev-b", true).await, Err(BrowserError::Forbidden(_))));
        assert!(mgr.status("b1", "dev-a").running);
        assert_eq!(mgr.lock_state("b1").as_wire(), "humanTakeover");

        // Even if a stale/injected second session existed, close cannot kill another device's session.
        mgr.sessions.locked().insert(
            "rogue-sid".into(),
            BrowserSession {
                session_id: "rogue-sid".into(),
                bot_id: "b1".into(),
                owner_device_key: "dev-b".into(),
                viewport: Viewport::default(),
                input_timestamps: VecDeque::new(),
            },
        );
        assert!(matches!(mgr.close("rogue-sid", "dev-b", true).await, Err(BrowserError::Forbidden(_))));
        mgr.sessions.locked().remove("rogue-sid");

        // Once dev-a closes cleanly, dev-b can open its own session.
        mgr.close(&opened_a.session_id, "dev-a", false).await.unwrap();
        assert_eq!(mgr.lock_state("b1"), BrowserLockState::Idle);
        let opened_b = mgr.open_session("b1", "dev-b", None, None, None).await.unwrap();
        assert_ne!(opened_b.session_id, opened_a.session_id);
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn full_stream_queue_terminates_cleanly_on_close_without_hang() {
        use futures::StreamExt as _;

        let launcher = MockLauncher::new();
        let mgr = BrowserManager::with_deps(
            19222,
            Duration::from_mins(10),
            launcher,
            Arc::new(PublicDns),
            Arc::new(|_| vec![]),
        );

        let opened = mgr.open_session("b1", "local", None, None, None).await.unwrap();
        let stream = mgr.subscribe(&opened.session_id, "local").await.unwrap();
        let browser = mgr.running_browser("b1").unwrap();

        // Fill the 32-item mpsc buffer without draining `stream`, then close the session.
        for _ in 0..40 {
            browser.cdp.emit_meta_to_subscriber();
        }
        mgr.close(&opened.session_id, "local", false).await.unwrap();

        let drained: Vec<Value> = tokio::time::timeout(Duration::from_secs(2), stream.collect())
            .await
            .expect("stream must terminate promptly even when queue was full");
        assert!(!drained.is_empty());
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_during_launch_kills_newly_launched_browser_and_returns_error() {
        struct SlowLauncher {
            entered: Arc<Notify>,
            release: Arc<Notify>,
            mocks: Mutex<Vec<Arc<MockCdp>>>,
        }
        impl BrowserLauncher for SlowLauncher {
            fn available_binary(&self) -> Option<String> {
                Some("/mock/chrome".to_owned())
            }
            fn launch<'a>(
                &'a self,
                _bot_id: &'a str,
                _profile_dir: &'a Path,
            ) -> Pin<Box<dyn Future<Output = Result<LaunchedBrowser, BrowserError>> + Send + 'a>> {
                Box::pin(async move {
                    self.entered.notify_waiters();
                    self.release.notified().await;
                    let mock = MockCdp::start().await;
                    let port = mock.port();
                    let ws_path = mock.ws_path().to_owned();
                    self.mocks.locked().push(mock);
                    Ok(LaunchedBrowser { cdp_port: port, ws_path, child: None })
                })
            }
        }

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let launcher = Arc::new(SlowLauncher {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            mocks: Mutex::default(),
        });
        let mgr = BrowserManager::with_deps(
            19222,
            Duration::from_mins(10),
            launcher,
            Arc::new(PublicDns),
            Arc::new(|_| vec![]),
        );

        let mgr_open = Arc::clone(&mgr);
        let open_task = tokio::spawn(async move { mgr_open.open_session("b1", "local", None, None, None).await });

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("SlowLauncher::launch must be entered");
        mgr.shutdown().await;
        release.notify_waiters();

        let res = tokio::time::timeout(Duration::from_secs(2), open_task).await.unwrap().unwrap();
        assert!(matches!(res, Err(BrowserError::Unavailable(_))));
        assert!(!mgr.status("b1", "local").running);
        assert!(mgr.slots.locked().is_empty());
    }

    #[tokio::test]
    async fn crashed_browser_marks_not_running_and_reaps_even_during_takeover() {
        let launcher = MockLauncher::new();
        let mgr = BrowserManager::with_deps(
            19222,
            Duration::from_mins(10),
            launcher.clone(),
            Arc::new(PublicDns),
            Arc::new(|_| vec![]),
        );

        let s1 = mgr.open_session("b1", "local", None, None, None).await.unwrap();
        let _s2 = mgr.open_session("b2", "local", None, None, None).await.unwrap();
        mgr.takeover(None, "b1", &s1.session_id, "local", true, false).await.unwrap();
        assert_eq!(mgr.lock_state("b1").as_wire(), "humanTakeover");

        let mock_b1 = launcher.mock_for("b1").unwrap();
        mock_b1.simulate_crash();

        // Wait briefly for CDP io_task to observe closed WS and mark is_closed().
        tokio::time::timeout(Duration::from_secs(2), async {
            while mgr.status("b1", "local").running {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("crashed browser must report running=false");

        assert_eq!(mgr.lock_state("b1"), BrowserLockState::Idle);
        // Slot reclaimed so b3 can immediately launch under the 2-process cap.
        let s3 = mgr.open_session("b3", "local", None, None, None).await.unwrap();
        assert!(mgr.status("b3", "local").running);
        mgr.close(&s3.session_id, "local", true).await.unwrap();
        mgr.shutdown().await;
    }
}
