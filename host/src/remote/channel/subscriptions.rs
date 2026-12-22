//! Private encrypted channel subscriptions.

use super::*;
use tokio::sync::watch;

/// Who may keep receiving one kind of subscription.
type Gate = fn(&Hub, &str) -> bool;

/// Keep checking permissions even while a slow device fills the outbound queue.
pub(super) async fn send_allowed(
    hub: &Hub,
    owner: &str,
    allowed: Gate,
    auth: &mut watch::Receiver<u64>,
    tx: &mpsc::Sender<ToDevice>,
    packet: Value,
) -> bool {
    if !allowed(hub, owner) {
        return false;
    }
    let send = tx.send(ToDevice::Inner(packet));
    tokio::pin!(send);
    loop {
        tokio::select! {
            biased;
            changed = auth.changed() => {
                if changed.is_err() || !allowed(hub, owner) { return false; }
            }
            result = &mut send => return result.is_ok(),
        }
    }
}

impl Channel {
    pub(super) async fn subscribe(&self, id: u64, kind: &str, b: &Value) {
        if self.count(true) >= MAX_SUBS {
            self.send(err(id, 429, "too many subscriptions")).await;
            return;
        }
        // Subscribe before reserving the receiver so permission changes cannot fall
        // between the initial authorization and the spawned subscription task.
        let mut auth = self.hub.auth.subscribe();
        let stream = match kind {
            "events" => match api::events_stream(
                &self.hub,
                b["since"].as_i64().unwrap_or(0),
                b["client"].as_str(),
                &self.caller,
            ) {
                Ok(s) => s.boxed(),
                Err(e) => {
                    let status =
                        if e.downcast_ref::<api::event_lease::EventLeaseExhausted>().is_some() { 429 } else { 500 };
                    self.send(err(id, status, &format!("{e:#}"))).await;
                    return;
                }
            },
            "screenCandidates" => {
                if let Err(error) = devices::permit(&self.caller, "screenCandidates") {
                    self.send(err(id, 403, &error.to_string())).await;
                    return;
                }
                match self.hub.screen.candidates(b["session"].as_str().unwrap_or_default(), self.caller.device_key()) {
                    Ok(stream) => stream.boxed(),
                    Err(error) => {
                        self.send(err(id, 400, &error.to_string())).await;
                        return;
                    }
                }
            }
            "term" => {
                let stream = match api::term_events(&self.hub, b["term"].as_str().unwrap_or_default()) {
                    Ok(Some(stream)) => stream,
                    Ok(None) => {
                        self.send(err(id, 404, "that terminal is gone")).await;
                        return;
                    }
                    Err(error) => {
                        let status = if error.downcast_ref::<api::event_lease::EventLeaseExhausted>().is_some() {
                            429
                        } else {
                            500
                        };
                        self.send(err(id, status, &format!("{error:#}"))).await;
                        return;
                    }
                };
                stream.boxed()
            }
            "browser" => {
                if let Err(error) = devices::permit(&self.caller, "browserOpen") {
                    self.send(err(id, 403, &error.to_string())).await;
                    return;
                }
                let sid = b["sessionId"].as_str().unwrap_or_default();
                match api::browser_stream(&self.hub, sid, &self.caller).await {
                    Ok(stream) => stream.boxed(),
                    Err(error) => {
                        let (status, message) = api::error_status(&error);
                        self.send(err(id, status.as_u16(), &message)).await;
                        return;
                    }
                }
            }
            _ => {
                self.send(err(id, 400, "unknown subscription")).await;
                return;
            }
        };
        let allowed: Gate = match kind {
            "screenCandidates" => devices::may_view_screen,
            "browser" => devices::may_use_browser,
            _ => |_, _| true,
        };
        let is_browser = kind == "browser";
        let hub = self.hub.clone();
        let owner = self.caller.device_key().to_owned();
        let (jobs, tx) = (self.jobs.clone(), self.tx.clone());
        // Held while spawning so the task can't finish (and remove itself) before it's listed.
        let mut list = self.jobs.locked();
        let task = tokio::spawn(async move {
            let mut stream = stream;
            loop {
                if !allowed(&hub, &owner) {
                    break;
                }
                let ev = tokio::select! {
                    biased;
                    changed = auth.changed() => {
                        if changed.is_err() || !allowed(&hub, &owner) { break; }
                        continue;
                    }
                    event = stream.next() => { let Some(event) = event else { break }; event }
                };
                if !send_allowed(&hub, &owner, allowed, &mut auth, &tx, json!({"id": id, "ev": ev})).await {
                    break;
                }
            }
            if is_browser && !allowed(&hub, &owner) {
                hub.browser.revoke_device_sessions(&owner);
            }
            // Dropping a screen receiver closes its viewer, even if the final end
            // notification cannot yet fit in this device's outgoing queue.
            drop(stream);
            if jobs.locked().remove(&id).is_some() {
                let _ = tx.send(ToDevice::Inner(json!({"id": id, "end": true}))).await;
            }
        });
        list.insert(id, Job::Sub(task.abort_handle()));
    }
}
