//! An MCP server a bot's chat should have and hasn't (a project's `.mcp.json` server that didn't start, a connector
//! that can't run here), told in that chat once in [`QUIET`] per server, so one that keeps failing doesn't fill it.

use crate::LockExt;
use crate::hub::Hub;
use crate::store::{EntryKind, Lane};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The same server is told in a chat once in this long.
const QUIET: Duration = Duration::from_mins(10);

/// The kinds of server told about, so a connector and a project server of one name stay apart.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Server {
    Project,
    Connector,
    ConnectorReconnect,
}

/// When each server was last told in each chat: (chat, kind, name).
type Told = HashMap<(String, Server, String), Instant>;

static TOLD: Mutex<Option<Told>> = Mutex::new(None);

/// Puts `text` in `bot`'s chat as an error notice unless `server` `name` was told there in the last [`QUIET`];
/// whether it did.
pub fn tell(hub: &Hub, bot: &str, server: Server, name: &str, text: &str) -> bool {
    tell_on(hub, &Lane::main(bot), server, name, &json!({"text": text, "style": "error"}))
}

/// Puts `data` as a notice on `lane` unless `server` `name` was told in `lane.chat` in the last [`QUIET`];
/// whether it did.
pub fn tell_on(hub: &Hub, lane: &Lane, server: Server, name: &str, data: &Value) -> bool {
    {
        let mut told = TOLD.locked();
        let told = told.get_or_insert_with(HashMap::new);
        let key = (lane.chat.clone(), server, name.to_owned());
        if told.get(&key).is_some_and(|at| at.elapsed() < QUIET) {
            return false;
        }
        told.insert(key, Instant::now());
    }
    hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(&lane.chat), data);
    true
}

/// Clears the notice cooldown for `(server, name)` across all chats (for example after reconnecting).
pub fn clear(server: Server, name: &str) {
    let mut told = TOLD.locked();
    if let Some(map) = told.as_mut() {
        map.retain(|k, _| !(k.1 == server && k.2 == name));
    }
}
