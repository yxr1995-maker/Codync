//! The new/edit group chat form.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use super::{After, App, Bot, Editor, GroupField, GroupForm, Overlay};

impl App {
    pub(super) fn new_group(&mut self) {
        self.overlays.push(Overlay::Group(GroupForm {
            group_id: None,
            name: Editor::default(),
            about: Editor::default(),
            workspace: None,
            members: vec![],
            field: GroupField::Bots,
            cursor: 0,
            error: None,
            saving: false,
        }));
    }

    /// Bots a group can hold: the roster's agents, plus hidden ones already in it.
    pub fn group_candidates(&self, members: &[String]) -> Vec<&Bot> {
        let mut v: Vec<&Bot> = self.roster().into_iter().filter(|b| !b.group).collect();
        v.extend(self.bots.values().filter(|b| b.hidden && !b.group && members.contains(&b.id)));
        v
    }

    /// "Alice, Bob" when no name is typed.
    pub fn group_default_name(&self, members: &[String]) -> String {
        let names: Vec<&str> = members.iter().filter_map(|m| self.bots.get(m)).map(|b| b.name.as_str()).collect();
        names.join(", ")
    }

    pub(super) fn group_key(&mut self, mut g: GroupForm, k: KeyEvent) -> Option<Overlay> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let n = self.group_candidates(&g.members).len();
        let about = g.group_id.is_some();
        match k.code {
            KeyCode::Esc => return None,
            KeyCode::Enter | KeyCode::Char(' ') if g.field == GroupField::Workspace => {
                let start = g.workspace.clone().unwrap_or_default();
                self.overlays.push(Overlay::Group(g));
                self.open_folder(&start);
                return None;
            }
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Char('x') if g.field == GroupField::Workspace => {
                g.workspace = None;
                g.error = None;
            }
            KeyCode::Enter => self.save_group(&mut g),
            KeyCode::Char('s') if ctrl => self.save_group(&mut g),
            KeyCode::Tab => g.field = g.field.next(about),
            KeyCode::BackTab => g.field = g.field.prev(about),
            KeyCode::Down if g.field != GroupField::Bots => g.field = g.field.next(about),
            KeyCode::Down => g.cursor = (g.cursor + 1).min(n.saturating_sub(1)),
            KeyCode::Up if matches!(g.field, GroupField::About | GroupField::Workspace) => {
                g.field = g.field.prev(about);
            }
            KeyCode::Up if g.field == GroupField::Bots && g.cursor == 0 => g.field = g.field.prev(about),
            KeyCode::Up if g.field == GroupField::Bots => g.cursor -= 1,
            KeyCode::Char(' ') if g.field == GroupField::Bots => {
                let id = self.group_candidates(&g.members).get(g.cursor).map(|b| b.id.clone());
                if let Some(id) = id {
                    g.error = None;
                    if let Some(i) = g.members.iter().position(|m| *m == id) {
                        g.members.remove(i);
                    } else {
                        g.members.push(id);
                    }
                }
            }
            _ if g.field == GroupField::Name => {
                g.name.key(k);
            }
            _ if g.field == GroupField::About => {
                g.about.key(k);
            }
            _ => {}
        }
        Some(Overlay::Group(g))
    }

    fn save_group(&mut self, g: &mut GroupForm) {
        if g.saving {
            return;
        }
        if g.members.is_empty() {
            g.error = Some("Pick at least one bot.".into());
            return;
        }
        let typed = g.name.text.trim();
        let name = if typed.is_empty() { self.group_default_name(&g.members) } else { typed.to_owned() };
        let mut body = json!({"name": name, "members": g.members, "description": g.about.text.trim()});
        g.saving = true;
        g.error = None;
        if let Some(id) = &g.group_id {
            body["id"] = id.clone().into();
            body["projects"] = json!(g.workspace.as_deref().map_or_else(Vec::new, |ws| vec![ws]));
            self.call("updateBot", body, After::Saved);
        } else {
            body["id"] = "".into();
            body["kind"] = "group".into();
            if let Some(ws) = g.workspace.as_deref() {
                body["projects"] = json!([ws]);
            }
            self.call("createBot", body, After::Saved);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Client, next_request, recording_host, test_app};
    use super::*;

    fn request_json(raw: &str) -> serde_json::Value {
        let (_, body) = raw.split_once("\r\n\r\n").expect("http request body");
        serde_json::from_str(body).expect("json body")
    }

    #[test]
    fn a_new_group_has_no_about_and_an_edited_one_keeps_it() {
        let mut app = test_app();
        app.bots.insert("a".into(), Bot::parse(&json!({"id": "a", "name": "Ada"})).expect("a bot"));
        app.new_group();
        let Some(Overlay::Group(mut g)) = app.overlays.pop() else { panic!("the group form opens") };
        let mut fields = vec![];
        for code in [
            KeyCode::Tab,
            KeyCode::Tab,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::BackTab,
            KeyCode::Down,
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Up,
        ] {
            let Some(Overlay::Group(next)) = app.group_key(g, KeyEvent::from(code)) else { panic!("stays open") };
            g = next;
            fields.push(g.field);
        }
        let (n, w, b) = (GroupField::Name, GroupField::Workspace, GroupField::Bots);
        assert_eq!(fields, [n, w, b, w, n, w, b, w, n], "creating skips About and includes Workspace");
        let Some(Overlay::Group(g)) = app.group_key(g, KeyEvent::from(KeyCode::Char('x'))) else { panic!("stays") };
        assert_eq!(g.name.text, "x");
        let group = json!({"id": "g", "kind": "group", "name": "Team", "members": ["a"], "projects": ["/repo/app"]});
        app.bots.insert("g".into(), Bot::parse(&group).expect("a group"));
        app.selected = Some("g".into());
        app.edit_bot();
        let Some(Overlay::Group(mut g)) = app.overlays.pop() else { panic!("the group editor opens") };
        assert_eq!(g.workspace.as_deref(), Some("/repo/app"));
        let mut fields = vec![];
        for _ in 0..4 {
            let Some(Overlay::Group(next)) = app.group_key(g, KeyEvent::from(KeyCode::Tab)) else { panic!("stays") };
            g = next;
            fields.push(g.field);
        }
        assert_eq!(fields, [GroupField::About, w, b, n]);
    }

    #[tokio::test]
    async fn group_workspace_picks_clears_and_serializes_projects() {
        let (base, mut requests) = recording_host().await;
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Client::new(&base, Some("token")), tx, String::new());
        app.bots.insert("a".into(), Bot::parse(&json!({"id": "a", "name": "Ada"})).expect("a bot"));
        app.new_group();
        let Some(Overlay::Group(g)) = app.overlays.pop() else { panic!("group form") };
        let Some(Overlay::Group(mut g)) = app.group_key(g, KeyEvent::from(KeyCode::Char(' '))) else {
            panic!("pick bot");
        };
        assert_eq!(g.members, ["a"]);

        // Saving a new group without a workspace omits projects.
        app.save_group(&mut g);
        let req = next_request(&mut requests).await;
        assert!(req.contains("/api/createBot"), "{req}");
        assert_eq!(request_json(&req).get("projects"), None);
        g.saving = false;

        // Choosing a folder sets workspace via folder_chosen and sends [ws] on create.
        g.field = GroupField::Workspace;
        assert!(app.group_key(g, KeyEvent::from(KeyCode::Enter)).is_none(), "opens folder picker over Group");
        let _ = next_request(&mut requests).await; // listDirs triggered by open_folder
        assert!(matches!(app.overlays.last(), Some(Overlay::Folder(_))));
        app.overlays.pop();
        app.folder_chosen("/repo/team".into());
        let Some(Overlay::Group(mut g)) = app.overlays.pop() else { panic!("group restored") };
        assert_eq!(g.workspace.as_deref(), Some("/repo/team"));
        app.save_group(&mut g);
        let req = next_request(&mut requests).await;
        assert!(req.contains("/api/createBot"), "{req}");
        assert_eq!(request_json(&req)["projects"], json!(["/repo/team"]));

        // Editing an existing group preserves workspace and sends [] when cleared.
        let group = json!({"id": "g1", "kind": "group", "name": "Team", "members": ["a"], "projects": ["/repo/team"]});
        app.bots.insert("g1".into(), Bot::parse(&group).expect("group"));
        app.edit_bot_of("g1");
        let Some(Overlay::Group(mut g)) = app.overlays.pop() else { panic!("editor") };
        app.save_group(&mut g);
        let req = next_request(&mut requests).await;
        assert!(req.contains("/api/updateBot"), "{req}");
        assert_eq!(request_json(&req)["projects"], json!(["/repo/team"]));
        g.saving = false;
        g.field = GroupField::Workspace;
        let Some(Overlay::Group(mut g)) = app.group_key(g, KeyEvent::from(KeyCode::Char('x'))) else {
            panic!("clear workspace");
        };
        assert_eq!(g.workspace, None);
        app.save_group(&mut g);
        let req = next_request(&mut requests).await;
        assert!(req.contains("/api/updateBot"), "{req}");
        assert_eq!(request_json(&req)["projects"], json!([]));
    }
}
