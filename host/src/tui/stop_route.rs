//! What Stop means in the surface the user is reading. The host owns the authority: a group's `stop` stops its room,
//! a chat's stops that chat, and a work thread's `stopWork` stops one task. A read-only thread has nothing to stop.
//! A subagent runs inside its agent's turn here: stopping that turn stops the agent and its subagents together (there
//! is no separate subagent stop on the wire).

use super::app::{After, App, Status};
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::tui) enum StopContext {
    ReadOnly,
    Group(String),
    Chat(String),
    Work { bot: String, task: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::tui) enum StopTarget {
    None,
    Bot(String),
    Work { bot: String, task: String },
}

/// The one call a Stop in `context` should make; never guesses a task the surface didn't name.
pub(in crate::tui) fn stop_target(context: &StopContext) -> StopTarget {
    match context {
        StopContext::ReadOnly => StopTarget::None,
        StopContext::Work { bot, task } => StopTarget::Work { bot: bot.clone(), task: task.clone() },
        StopContext::Group(bot) | StopContext::Chat(bot) => StopTarget::Bot(bot.clone()),
    }
}

impl App {
    /// The selected bot's Stop context: a group stops its room; a two-bot conversation is read-only here.
    pub(in crate::tui) fn selected_stop_context(&self) -> Option<StopContext> {
        let bot = self.bot()?;
        Some(if bot.conversation {
            StopContext::ReadOnly
        } else if bot.group {
            StopContext::Group(bot.id.clone())
        } else {
            StopContext::Chat(bot.id.clone())
        })
    }

    /// Stop what the surface names, through the same host calls the key paths already used.
    pub(in crate::tui) fn stop_in(&mut self, context: &StopContext, via: Option<&str>) {
        match stop_target(context) {
            StopTarget::None => self.flash("Nothing to stop"),
            StopTarget::Bot(bot) => {
                let mut body = json!({"botId": bot});
                if let Some(via) = via {
                    body["via"] = json!(via);
                }
                self.call("stop", body, After::Nothing);
                self.flash("Stopping…");
            }
            StopTarget::Work { bot, task } => {
                self.call("stopWork", json!({"botId": bot, "taskId": task}), After::Nothing);
                self.flash("Stopping…");
            }
        }
    }

    /// `s` on the selected row: only a working or needs-you turn is stopped; a waiting resend keeps its own path.
    pub(in crate::tui) fn stop_selected_turn(&mut self) -> bool {
        let Some(bot) = self.bot() else { return false };
        if !matches!(bot.status, Status::Working | Status::NeedsYou) {
            return false;
        }
        let context = self.selected_stop_context().unwrap_or(StopContext::ReadOnly);
        self.stop_in(&context, None);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{StopContext, StopTarget, stop_target};

    #[test]
    fn stop_routes_by_the_surface_the_user_is_reading() {
        assert_eq!(stop_target(&StopContext::ReadOnly), StopTarget::None);
        assert_eq!(stop_target(&StopContext::Group("g".into())), StopTarget::Bot("g".into()));
        assert_eq!(stop_target(&StopContext::Chat("b".into())), StopTarget::Bot("b".into()));
        assert_eq!(
            stop_target(&StopContext::Work { bot: "b".into(), task: "t".into() }),
            StopTarget::Work { bot: "b".into(), task: "t".into() }
        );
    }
}
