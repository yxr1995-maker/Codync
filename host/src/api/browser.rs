//! Remote browser RPC methods (`browser*`) and local/channel stream entrypoint.

use super::devices::{self, Caller};
use super::{str_arg, validated_bot_id};
use crate::browser::{BrowserError, BrowserInputEvent, BrowserStream, NavAction};
use crate::hub::Hub;
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::ops::ControlFlow;
use std::sync::Arc;

pub(super) async fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    let result = match method {
        "browserStatus" => {
            let bot_id = validated_bot_id(hub, &b)?;
            let status = hub.browser.status(&bot_id, caller.device_key());
            serde_json::to_value(status)?
        }
        "browserOpen" => {
            let bot_id = validated_bot_id(hub, &b)?;
            let url = opt_str_arg(&b, "url")?;
            let width = opt_u32_arg(&b, "width")?;
            let height = opt_u32_arg(&b, "height")?;
            let opened = hub.browser.open_session(&bot_id, caller.device_key(), url, width, height).await?;
            serde_json::to_value(opened)?
        }
        "browserNavigate" => {
            let session_id = str_arg(&b, "sessionId")?;
            let url = opt_str_arg(&b, "url")?;
            let action = opt_nav_action(&b)?;
            let meta = hub.browser.navigate(session_id, caller.device_key(), url, action).await?;
            json!({"url": meta.url, "title": meta.title})
        }
        "browserInput" => {
            let session_id = str_arg(&b, "sessionId")?;
            let raw_event = b.get("event").ok_or_else(|| BrowserError::BadRequest("`event` is required".into()))?;
            let event: BrowserInputEvent = serde_json::from_value(raw_event.clone())
                .map_err(|_| BrowserError::BadRequest("invalid browser input `event`".into()))?;
            hub.browser.input(session_id, caller.device_key(), event).await?;
            json!({})
        }
        "browserResize" => {
            let session_id = str_arg(&b, "sessionId")?;
            let width = req_u32_arg(&b, "width")?;
            let height = req_u32_arg(&b, "height")?;
            let viewport = hub.browser.resize(session_id, caller.device_key(), width, height).await?;
            json!({"viewport": viewport})
        }
        "browserFrameAck" => {
            let session_id = str_arg(&b, "sessionId")?;
            let seq = b
                .get("seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| BrowserError::BadRequest("`seq` must be a non-negative integer".into()))?;
            hub.browser.frame_ack(session_id, caller.device_key(), seq)?;
            json!({})
        }
        "browserTakeover" => {
            let bot_id = validated_bot_id(hub, &b)?;
            let session_id = str_arg(&b, "sessionId")?;
            let on = b
                .get("on")
                .and_then(Value::as_bool)
                .ok_or_else(|| BrowserError::BadRequest("`on` must be a boolean".into()))?;
            let resume_bot = opt_bool_arg(&b, "resumeBot")?.unwrap_or(false);
            let state =
                hub.browser.takeover(Some(hub), &bot_id, session_id, caller.device_key(), on, resume_bot).await?;
            json!({"state": state})
        }
        "browserClose" => {
            let session_id = str_arg(&b, "sessionId")?;
            let stop_browser = opt_bool_arg(&b, "stopBrowser")?.unwrap_or(false);
            hub.browser.close(session_id, caller.device_key(), stop_browser).await?;
            json!({})
        }
        _ => return Ok(ControlFlow::Continue(b)),
    };
    Ok(ControlFlow::Break(result))
}

/// Opens a live screencast + metadata stream for `session_id` after verifying caller scopes and ownership.
pub async fn browser_stream(hub: &Arc<Hub>, session_id: &str, caller: &Caller) -> Result<BrowserStream> {
    devices::permit(caller, "browserOpen")?;
    if session_id.trim().is_empty() {
        return Err(BrowserError::BadRequest("`sessionId` is required".into()).into());
    }
    Ok(hub.browser.subscribe(session_id, caller.device_key()).await?)
}

fn opt_str_arg<'a>(b: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            v.as_str().map(Some).ok_or_else(|| anyhow!(BrowserError::BadRequest(format!("`{key}` must be a string"))))
        }
    }
}

fn opt_bool_arg(b: &Value, key: &str) -> Result<Option<bool>> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            v.as_bool().map(Some).ok_or_else(|| anyhow!(BrowserError::BadRequest(format!("`{key}` must be a boolean"))))
        }
    }
}

fn opt_u32_arg(b: &Value, key: &str) -> Result<Option<u32>> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| BrowserError::BadRequest(format!("`{key}` must be a positive integer")))?;
            Ok(Some(n))
        }
    }
}

fn req_u32_arg(b: &Value, key: &str) -> Result<u32> {
    opt_u32_arg(b, key)?.ok_or_else(|| BrowserError::BadRequest(format!("`{key}` is required")).into())
}

fn opt_nav_action(b: &Value) -> Result<Option<NavAction>> {
    match b.get("action") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let act: NavAction = serde_json::from_value(v.clone())
                .map_err(|_| BrowserError::BadRequest("`action` must be `back`, `forward`, or `reload`".into()))?;
            Ok(Some(act))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt as _;
    use crate::agent::bot::Cmd;
    use crate::api::{dispatch, error_status};
    use crate::browser::cdp::mock_cdp::MockCdp;
    use crate::browser::manager::{BrowserLauncher, LaunchedBrowser};
    use crate::browser::policy::DnsResolver;
    use crate::prompt::Tag;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Scope, Store};
    use axum::http::StatusCode;
    use futures::StreamExt as _;
    use image::codecs::jpeg::JpegEncoder;
    use std::collections::HashMap;
    use std::future::Future;
    use std::net::IpAddr;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::time::Duration;

    struct TestLauncher {
        mocks: Mutex<HashMap<String, Arc<MockCdp>>>,
    }

    impl TestLauncher {
        fn new() -> Arc<Self> {
            Arc::new(Self { mocks: Mutex::default() })
        }

        fn mock_for(&self, bot_id: &str) -> Option<Arc<MockCdp>> {
            self.mocks.locked().get(bot_id).cloned()
        }
    }

    impl BrowserLauncher for TestLauncher {
        fn available_binary(&self) -> Option<String> {
            Some("/mock/chrome".to_owned())
        }

        fn launch<'a>(
            &'a self,
            bot_id: &'a str,
            _profile_dir: &'a Path,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<LaunchedBrowser, BrowserError>> + Send + 'a>> {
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

    struct TestDns;
    impl DnsResolver for TestDns {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<Vec<IpAddr>, BrowserError>> + Send + 'a>> {
            Box::pin(async move { Ok(vec!["93.184.216.34".parse().unwrap()]) })
        }
    }

    fn test_hub_with_mock_browser() -> (Arc<Hub>, Arc<TestLauncher>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("codync-api-browser-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let identity = Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "browser-api-test".into(), identity, "tok".into(), 19222);

        let launcher = TestLauncher::new();
        hub.browser.set_test_deps(launcher.clone(), Arc::new(TestDns));

        let bot: BotConfig = serde_json::from_value(json!({
            "id": "bot1", "name": "Bot 1", "backend": "claude", "cwd": "/tmp"
        }))
        .unwrap();
        let group: BotConfig = serde_json::from_value(json!({
            "id": "grp1", "kind": "group", "name": "Group", "members": ["bot1"]
        }))
        .unwrap();
        hub.store.save_bot(&bot).unwrap();
        hub.store.save_bot(&group).unwrap();
        (hub, launcher, dir)
    }

    fn tiny_jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_fn(32, 32, |_, _| image::Rgb([120, 180, 220]));
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(&mut buf, 80).encode_image(&img).unwrap();
        buf
    }

    #[tokio::test]
    async fn enforces_auth_scopes_bot_validation_and_session_ownership() {
        let (hub, _launcher, dir) = test_hub_with_mock_browser();
        let control_only = Caller::Device { key: "dev-a".into(), scopes: vec![Scope::Control] };
        let screen_only = Caller::Device { key: "dev-a".into(), scopes: vec![Scope::Screen] };
        let both_a = Caller::Device { key: "dev-a".into(), scopes: vec![Scope::Control, Scope::Screen] };
        let both_b = Caller::Device { key: "dev-b".into(), scopes: vec![Scope::Control, Scope::Screen] };

        // Device callers need BOTH Control and Screen.
        for caller in [&control_only, &screen_only] {
            let err = dispatch(&hub, caller, "browserStatus", json!({"botId": "bot1"})).await.unwrap_err();
            assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN);
        }

        // Rejects path traversal, missing bot, and group botId.
        for bad_id in ["../x", "a/b", ".", "missing-bot", "grp1"] {
            let err = dispatch(&hub, &both_a, "browserStatus", json!({"botId": bad_id})).await.unwrap_err();
            let status = error_status(&err).0;
            assert!(matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND), "{bad_id}: {status}");
        }

        let st = dispatch(&hub, &both_a, "browserStatus", json!({"botId": "bot1"})).await.unwrap();
        assert_eq!(st["available"], true);
        assert_eq!(st["running"], false);
        assert_eq!(st["state"], "idle");

        // Viewport bounds enforced.
        let bad_vp = dispatch(&hub, &both_a, "browserOpen", json!({"botId": "bot1", "width": 100})).await.unwrap_err();
        assert_eq!(error_status(&bad_vp).0, StatusCode::BAD_REQUEST);
        let bad_vp2 =
            dispatch(&hub, &both_a, "browserOpen", json!({"botId": "bot1", "height": 900})).await.unwrap_err();
        assert_eq!(error_status(&bad_vp2).0, StatusCode::BAD_REQUEST);

        // Open by dev-a; reused by dev-a; dev-b forbidden from operating dev-a's session or hijacking via browserOpen.
        let opened = dispatch(&hub, &both_a, "browserOpen", json!({"botId": "bot1"})).await.unwrap();
        let sid = opened["sessionId"].as_str().unwrap().to_owned();
        let reused = dispatch(&hub, &both_a, "browserOpen", json!({"botId": "bot1"})).await.unwrap();
        assert_eq!(reused["sessionId"], sid);

        let hijack_open = dispatch(&hub, &both_b, "browserOpen", json!({"botId": "bot1", "width": 640, "height": 480}))
            .await
            .unwrap_err();
        assert_eq!(error_status(&hijack_open).0, StatusCode::FORBIDDEN);

        for (method, body) in [
            ("browserNavigate", json!({"sessionId": sid, "url": "https://example.com"})),
            ("browserInput", json!({"sessionId": sid, "event": {"type": "text", "text": "hi"}})),
            ("browserResize", json!({"sessionId": sid, "width": 800, "height": 600})),
            ("browserFrameAck", json!({"sessionId": sid, "seq": 1})),
            ("browserTakeover", json!({"botId": "bot1", "sessionId": sid, "on": true})),
            ("browserClose", json!({"sessionId": sid})),
        ] {
            let err = dispatch(&hub, &both_b, method, body).await.unwrap_err();
            assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN, "{method} must reject non-owner");
        }
        assert!(browser_stream(&hub, &sid, &both_b).await.is_err());

        // Enter takeover as dev-a, then revoke dev-a -> takeover released, session gone, dev-b can open.
        hub.store
            .put_device(&crate::store::Device {
                key: "dev-a".into(),
                name: "Dev A".into(),
                platform: "ios".into(),
                scopes: vec![Scope::Control, Scope::Screen],
                source: crate::store::DeviceSource::Local,
                grant_id: None,
                lease_until: None,
                created_at: 0,
                last_seen_at: None,
                account: crate::store::DeviceAccount::SignedOut,
            })
            .unwrap();
        let taken = dispatch(&hub, &both_a, "browserTakeover", json!({"botId": "bot1", "sessionId": sid, "on": true}))
            .await
            .unwrap();
        assert_eq!(taken["state"], "humanTakeover");
        assert!(hub.revoke_device("dev-a").unwrap());

        let st_after = dispatch(&hub, &both_b, "browserStatus", json!({"botId": "bot1"})).await.unwrap();
        assert_eq!(st_after["state"], "idle");
        let opened_b = dispatch(&hub, &both_b, "browserOpen", json!({"botId": "bot1"})).await.unwrap();
        assert_ne!(opened_b["sessionId"], sid);

        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn enforces_ssrf_viewport_rate_limit_stream_backpressure_and_takeover_resume() {
        let (hub, launcher, dir) = test_hub_with_mock_browser();
        let mut bot_rx = hub.attach_bot_for_test("bot1");
        let caller = Caller::Local;

        let opened = dispatch(&hub, &caller, "browserOpen", json!({"botId": "bot1", "width": 800, "height": 600}))
            .await
            .unwrap();
        let sid = opened["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(opened["viewport"], json!({"width": 800, "height": 600}));

        // SSRF blocked on browserNavigate; mutually exclusive url/action enforced.
        let ssrf = dispatch(&hub, &caller, "browserNavigate", json!({"sessionId": sid, "url": "file:///etc/passwd"}))
            .await
            .unwrap_err();
        assert_eq!(error_status(&ssrf).0, StatusCode::FORBIDDEN);
        let both = dispatch(
            &hub,
            &caller,
            "browserNavigate",
            json!({"sessionId": sid, "url": "https://example.com", "action": "reload"}),
        )
        .await
        .unwrap_err();
        assert_eq!(error_status(&both).0, StatusCode::BAD_REQUEST);

        let nav = dispatch(&hub, &caller, "browserNavigate", json!({"sessionId": sid, "url": "https://example.com"}))
            .await
            .unwrap();
        assert_eq!(nav["url"], "https://example.com");

        // Resize & input coordinate + text size checks.
        let resized = dispatch(&hub, &caller, "browserResize", json!({"sessionId": sid, "width": 640, "height": 480}))
            .await
            .unwrap();
        assert_eq!(resized["viewport"], json!({"width": 640, "height": 480}));

        let oob = dispatch(
            &hub,
            &caller,
            "browserInput",
            json!({"sessionId": sid, "event": {"type": "mouse", "kind": "down", "x": 700, "y": 100}}),
        )
        .await
        .unwrap_err();
        assert_eq!(error_status(&oob).0, StatusCode::BAD_REQUEST);

        let oversized_text = "x".repeat(8193);
        let too_big = dispatch(
            &hub,
            &caller,
            "browserInput",
            json!({"sessionId": sid, "event": {"type": "paste", "text": oversized_text}}),
        )
        .await
        .unwrap_err();
        assert_eq!(error_status(&too_big).0, StatusCode::BAD_REQUEST);

        // Rate limit: 2 prior rejected `browserInput` calls + 58 valid calls = 60 req/s succeeds, 61st fails with 429.
        for i in 0..58 {
            dispatch(
                &hub,
                &caller,
                "browserInput",
                json!({"sessionId": sid, "event": {"type": "mouse", "kind": "move", "x": f64::from(i), "y": 10.0}}),
            )
            .await
            .unwrap();
        }
        let rate_err = dispatch(
            &hub,
            &caller,
            "browserInput",
            json!({"sessionId": sid, "event": {"type": "mouse", "kind": "move", "x": 10.0, "y": 10.0}}),
        )
        .await
        .unwrap_err();
        assert_eq!(error_status(&rate_err).0, StatusCode::TOO_MANY_REQUESTS);

        // Stream subscription starts screencast, enforces Ack backpressure, and stops on Drop.
        let mut stream = browser_stream(&hub, &sid, &caller).await.unwrap();
        let meta = tokio::time::timeout(Duration::from_secs(2), stream.next()).await.unwrap().unwrap();
        assert_eq!(meta["type"], "meta");
        let mock = launcher.mock_for("bot1").unwrap();
        assert!(mock.wait_for_call(|c| c.method == "Page.startScreencast", Duration::from_secs(2)).await.is_some());

        let jpg = tiny_jpeg();
        mock.inject_screencast_frame(1, &jpg, 640, 480);
        let frame_ev = tokio::time::timeout(Duration::from_secs(2), stream.next()).await.unwrap().unwrap();
        assert_eq!(frame_ev["type"], "frame");
        let seq = frame_ev["seq"].as_u64().unwrap();
        dispatch(&hub, &caller, "browserFrameAck", json!({"sessionId": sid, "seq": seq})).await.unwrap();

        // Dropping stream immediately triggers Page.stopScreencast.
        drop(stream);
        assert!(mock.wait_for_call(|c| c.method == "Page.stopScreencast", Duration::from_secs(2)).await.is_some());

        // Re-subscribe, enter takeover, then exit with resumeBot: true -> stops stream & injects CodyncNote.
        let mut stream2 = browser_stream(&hub, &sid, &caller).await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), stream2.next()).await.unwrap();
        let t_on = dispatch(&hub, &caller, "browserTakeover", json!({"botId": "bot1", "sessionId": sid, "on": true}))
            .await
            .unwrap();
        assert_eq!(t_on["state"], "humanTakeover");
        let meta_takeover = tokio::time::timeout(Duration::from_secs(2), stream2.next()).await.unwrap().unwrap();
        assert_eq!(meta_takeover["type"], "meta");
        assert_eq!(meta_takeover["state"], "humanTakeover");

        let t_off = dispatch(
            &hub,
            &caller,
            "browserTakeover",
            json!({"botId": "bot1", "sessionId": sid, "on": false, "resumeBot": true}),
        )
        .await
        .unwrap();
        assert_eq!(t_off["state"], "idle");

        let closed_ev = tokio::time::timeout(Duration::from_secs(2), stream2.next()).await.unwrap().unwrap();
        assert_eq!(closed_ev["type"], "closed");
        assert!(stream2.next().await.is_none());

        let cmd = tokio::time::timeout(Duration::from_secs(2), bot_rx.recv()).await.unwrap().unwrap();
        match cmd {
            Cmd::Send { text, .. } => assert!(text.contains(Tag::CodyncNote.name())),
            _ => panic!("expected Cmd::Send"),
        }

        dispatch(&hub, &caller, "browserClose", json!({"sessionId": sid, "stopBrowser": true})).await.unwrap();
        assert_eq!(dispatch(&hub, &caller, "browserStatus", json!({"botId": "bot1"})).await.unwrap()["running"], false);

        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
