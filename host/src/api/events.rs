//! Event streams shared by SSE and channels: catch-up then live events, and setup terminals.

use super::devices::Caller;
use crate::LockExt;
use crate::hub::Hub;
use anyhow::Result;
use futures::{Stream, StreamExt, stream};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{OwnedSemaphorePermit, broadcast};
use tokio_stream::wrappers::BroadcastStream;

/// Entries a fresh client receives per bot before paging with `history`.
const CATCH_UP_PER_BOT: i64 = 200;

/// A setup terminal's retained scrollback, then live output, ending immediately after `exit`.
/// Lag is not recoverable in-place: request a fresh attachment and close, never lose an exit silently.
pub fn term_events(hub: &Hub, id: &str) -> Result<Option<impl Stream<Item = Value> + Send + use<>>> {
    let Some(term) = hub.terms.get(id) else { return Ok(None) };
    let lease = hub.event_leases.acquire()?;
    let (head, rx) = term.attach();
    Ok(Some(leased(terminal_stream(head, rx), lease)))
}

fn terminal_stream(head: Vec<Value>, rx: broadcast::Receiver<Value>) -> impl Stream<Item = Value> + Send {
    let done = head.iter().any(|v| v["type"] == "exit");
    stream::iter(head).chain(live_events((!done).then_some(rx), |v| v["type"] == "exit"))
}

/// A bounded broadcast receiver must never advance past a gap. In particular, sending a
/// newer rev after `resync` could move the client's saved cursor past the missing final entry.
fn live_events(rx: Option<broadcast::Receiver<Value>>, ends: fn(&Value) -> bool) -> impl Stream<Item = Value> + Send {
    stream::unfold(rx.map(BroadcastStream::new), move |live| async move {
        let mut live = live?;
        match live.next().await? {
            Ok(v) => {
                let next = (!ends(&v)).then_some(live);
                Some((v, next))
            }
            Err(_) => Some((json!({"type": "resync"}), None)),
        }
    })
}

/// Keep admission through catch-up as well as live delivery. Cancellation/drop and natural
/// exhaustion both release the permit, with no task or queue on `Hub::emit_lock`.
fn leased(
    events: impl Stream<Item = Value> + Send + 'static,
    lease: OwnedSemaphorePermit,
) -> impl Stream<Item = Value> + Send {
    stream::unfold((Box::pin(events), lease), |(mut events, lease)| async move {
        events.next().await.map(|v| (v, (events, lease)))
    })
}

/// Counts a connected phone (pushes are held while one is connected) for as long as its stream lives.
struct PhoneClientGuard(Arc<Hub>);

impl PhoneClientGuard {
    fn new(hub: Arc<Hub>) -> Self {
        hub.phone_clients.fetch_add(1, Ordering::Relaxed);
        Self(hub)
    }
}

impl Drop for PhoneClientGuard {
    fn drop(&mut self) {
        self.0.phone_clients.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Event types only this computer's own apps receive.
const LOCAL_EVENTS: &[&str] = &["accessRequests", "cloud", "pairingRequests"];

#[cfg(test)]
mod tests;

/// Subscribes first, then yields a catch-up (everything after `since`, in rev order),
/// then live events. Duplicates are fine: clients upsert by id/rev. Shared by SSE and channels.
pub fn events_stream(
    hub: &Arc<Hub>,
    since: i64,
    client: Option<&str>,
    caller: &Caller,
) -> Result<impl Stream<Item = Value> + Send + use<>> {
    let lease = hub.event_leases.acquire()?;
    let live = live_events(Some(hub.events.subscribe()), |_| false);
    let mut catch_up: Vec<Value> = vec![];
    for bot in hub.bots_json(since)? {
        catch_up.push(json!({"type": "bot", "rev": bot["rev"], "bot": bot}));
    }
    for e in hub.store.entries_since(since, CATCH_UP_PER_BOT)? {
        catch_up.push(json!({"type": "entry", "rev": e.rev, "entry": e}));
    }
    catch_up.extend(crate::chat::artifacts::since(&hub.store, since));
    let icons = crate::icons::snapshot(&hub.store)?;
    catch_up.push(json!({"type": "icons", "icons": icons.icons, "iconsRevision": icons.icons_revision}));
    let plugins = hub.plugins.snapshot(&hub.store)?;
    let include_plugins = i64::try_from(plugins.rev).is_ok_and(|rev| rev > since) || !plugins.plugins.is_empty();
    if include_plugins {
        catch_up.push(json!({"type": "plugins.snapshot", "rev": plugins.rev, "plugins": plugins.plugins}));
    }
    catch_up.sort_by_key(|v| v["rev"].as_i64().unwrap_or(0));
    // What the voice of a call this device holds should have heard while it was away.
    catch_up.extend(crate::chat::calls::replay(caller.device_key()));
    let hello = json!({
        "type": "hello",
        "hostId": hub.host_id,
        "computerId": hub.identity.computer_id(),
        "rev": hub.store.current_rev(),
        "pluginsRev": plugins.rev,
        "usage": hub.usage.locked().visible(),
        "screen": hub.screen.state(),
        // Live state like the two above: a `network` event sent before this stream began is in it.
        "network": crate::network::status(hub),
        "agentSetups": hub.terms.setups(),
        // How many catch-up events follow: `rev` can be ahead of all of them (a write no event carries).
        "catchUp": catch_up.len(),
        "workflows": true,
    });
    catch_up.insert(0, hello);

    let local = matches!(caller, Caller::Local);
    let key = caller.device_key().to_owned();
    let phone = matches!(client, Some("ios" | "android"));
    let guard = Arc::new(phone.then(|| PhoneClientGuard::new(hub.clone())));
    let tail = live.filter_map(move |msg| {
        let _keep = guard.clone();
        let key = key.clone();
        async move {
            match msg {
                v if !local && v["type"].as_str().is_some_and(|t| LOCAL_EVENTS.contains(&t)) => None,
                // A phone gets its alerts as pushes.
                v if phone && v["type"] == "alert" => None,
                // What a call's voice should say goes to the device holding that call only.
                v if v["type"] == "call" && v["owner"] != key.as_str() => None,
                v => Some(v),
            }
        }
    });
    Ok(leased(stream::iter(catch_up).chain(tail), lease))
}
