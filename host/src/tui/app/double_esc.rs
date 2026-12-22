//! Double Esc in the terminal, as in the apps: Esc twice within [`DOUBLE_ESC`] stops the running turn, a single Esc
//! keeping its own meaning.

use super::{App, Status};
use std::time::{Duration, Instant};

/// How close two presses of Esc come to stop the running turn.
pub(super) const DOUBLE_ESC: Duration = Duration::from_millis(500);

impl App {
    /// An Esc outside every overlay: the second one within [`DOUBLE_ESC`] stops the selected bot's running turn
    /// (`stop`, as `s` does) and is used up; any other goes on to its own meaning.
    pub(super) fn double_esc(&mut self, now: Instant) -> bool {
        let second = self.esc_at.take().is_some_and(|at| now.duration_since(at) <= DOUBLE_ESC);
        let working =
            self.bot().filter(|b| matches!(b.status, Status::Working | Status::NeedsYou)).map(|b| b.id.clone());
        if second && let Some(id) = working {
            let context = self.selected_stop_context().unwrap_or(super::StopContext::Chat(id));
            self.stop_in(&context, Some("doubleEsc"));
            return true;
        }
        self.esc_at = Some(now);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Msg, test_app};
    use super::*;
    use serde_json::json;

    fn chat(status: &str) -> App {
        let mut app = test_app();
        app.on_msg(Msg::Event(json!({"type": "bot", "bot": {"id": "a", "name": "A", "status": status}})));
        app.selected = Some("a".into());
        app
    }

    #[tokio::test]
    async fn esc_twice_quickly_stops_a_running_turn_and_once_does_not() {
        let mut app = chat("working");
        let now = Instant::now();
        assert!(!app.double_esc(now), "the first Esc keeps its meaning");
        assert!(!app.double_esc(now + DOUBLE_ESC * 2), "too slow: a new first press");
        assert!(app.double_esc(now + DOUBLE_ESC * 2 + Duration::from_millis(200)));
        let mut idle = chat("idle");
        assert!(!idle.double_esc(now) && !idle.double_esc(now), "nothing runs: Esc only closes things");
    }
}
