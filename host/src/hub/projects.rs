//! A bot's projects: the user's folders it sends work to, the first its default (`BotConfig::projects`). The bot
//! itself always lives in its own folder (`cwd`); whatever sets `cwd` to another folder (an older app's folder picker,
//! a managing bot's `folder`, an import) puts that folder first among its projects instead.

mod migrate;
mod unstamp;

pub(crate) use migrate::migrate;
pub(crate) use unstamp::unstamp_shared_memory;

use super::Hub;
use crate::analytics::{self, Event};
use crate::store::BotConfig;
use anyhow::{Result, anyhow, ensure};
use serde_json::json;
use std::path::{Component, Path};

/// Whether `cfg` is a bot that has projects: not a thread or the box of threads without a bot (which works
/// in the user's home folder on purpose). Groups may bind at most one host workspace directory.
fn has_projects(cfg: &BotConfig) -> bool {
    !(cfg.is_thread() || cfg.plain)
}

/// A `cwd` that isn't the bot's own folder becomes its first project, and `cwd` empty, which `workspace::prepare`
/// fills with the bot's own folder. Groups never adopt `cwd` into `projects`.
pub(crate) fn adopt_cwd(cfg: &mut BotConfig) {
    if !has_projects(cfg)
        || cfg.is_group()
        || cfg.cwd.is_empty()
        || Path::new(&cfg.cwd) == crate::agent::workspace::path(&cfg.id)
    {
        return;
    }
    let folder = std::mem::take(&mut cfg.cwd);
    cfg.projects.insert(0, folder);
}

/// Makes `cfg`'s projects ready to save over `before` (none: a new bot): a new `cwd` taken in as the first, no two
/// alike, each new one an absolute folder that exists and isn't a system directory. One saved before whose folder went
/// since stays: an older app can't take it off. Groups may bind at most one project workspace, keeping `cwd` and
/// `shared_folders` empty.
pub(super) fn settle(cfg: &mut BotConfig, before: Option<&BotConfig>) -> Result<()> {
    if before.is_none_or(|b| b.cwd != cfg.cwd) {
        adopt_cwd(cfg);
    }
    if !has_projects(cfg) {
        cfg.projects.clear();
        cfg.shared_folders.clear();
        return Ok(());
    }
    dedupe(&mut cfg.projects);
    if cfg.is_group() {
        // Groups keep workspace only in `projects`; never leave a leftover `cwd` on the group row.
        cfg.cwd.clear();
        cfg.shared_folders.clear();
        ensure!(cfg.projects.len() <= 1, "a group can bind at most one workspace folder");
        for project in &cfg.projects {
            if before.is_some_and(|b| b.projects.contains(project)) {
                // Unrelated saves must still refuse a previously stored dangerous/relative path.
                crate::agent::workspace::check_project_safety(project)?;
            } else {
                check(project)?;
                crate::network::workspace_proxy::validate_group_workspace_dir(Path::new(project))?;
            }
        }
        return Ok(());
    }
    for project in &cfg.projects {
        if before.is_some_and(|b| b.projects.contains(project)) {
            crate::agent::workspace::check_project_safety(project)?;
        } else {
            check(project)?;
        }
    }
    shared_folders(cfg)
}

/// Keeps `cfg`'s shared folders to its projects (an older app that takes a project off sends none: its list goes
/// with it), each project's names once as [`shared_folder_name`] writes them, and refuses a name it refuses.
fn shared_folders(cfg: &mut BotConfig) -> Result<()> {
    let projects = &cfg.projects;
    cfg.shared_folders.retain(|project, _| projects.contains(project));
    for names in cfg.shared_folders.values_mut() {
        *names = names
            .iter()
            .map(|name| {
                shared_folder_name(name)
                    .ok_or_else(|| anyhow!("a shared folder is a folder inside its project, like node_modules: {name}"))
            })
            .collect::<Result<_>>()?;
        dedupe(names);
    }
    cfg.shared_folders.retain(|_, names| !names.is_empty());
    Ok(())
}

/// A shared folder's name (or a `.worktreeinclude` line) as the host keeps it: a plain path inside its project
/// (`node_modules`, `.cache/pip`), `/`-separated, without `./` or a trailing slash. None for nothing, an absolute
/// path or one with `..`.
pub(crate) fn shared_folder_name(typed: &str) -> Option<String> {
    let parts: Vec<_> = Path::new(typed.trim()).components().filter(|part| *part != Component::CurDir).collect();
    let plain = !parts.is_empty() && parts.iter().all(|part| matches!(part, Component::Normal(_)));
    plain.then(|| parts.iter().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

/// Each project once, where it first is.
fn dedupe(projects: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    projects.retain(|p| seen.insert(p.clone()));
}

/// A project the user adds: the full path of a folder that exists and is safe to work in.
fn check(project: &str) -> Result<()> {
    crate::agent::workspace::check_project_folder(project)
}

/// `bot_project_added` / `bot_project_removed` for a save that took `before` to `after`: how many, never which.
pub(super) fn changed(hub: &Hub, before: &[String], after: &[String]) {
    let added = after.iter().filter(|p| !before.contains(p)).count();
    let removed = before.iter().filter(|p| !after.contains(p)).count();
    for (event, count) in [(Event::BotProjectAdded, added), (Event::BotProjectRemoved, removed)] {
        if count > 0 {
            analytics::capture(hub, event, json!({"count": count}).as_object().cloned().unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "5f0c7a52-0000-4000-8000-00000000c0de";

    fn bot(extra: &serde_json::Value) -> BotConfig {
        let mut v = json!({"id": ID, "name": "a", "backend": "claude"});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    fn folder() -> String {
        let dir = std::env::temp_dir().join(format!("codync-project-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn a_project_cwd_becomes_the_first_project_and_the_bot_goes_home() {
        let (a, b) = (folder(), folder());
        let mut cfg = bot(&json!({"cwd": b, "projects": [a, b]}));
        settle(&mut cfg, None).unwrap();
        assert_eq!((cfg.cwd.as_str(), cfg.projects.clone()), ("", vec![b.clone(), a.clone()]), "front, deduped");

        let own = crate::agent::workspace::path(ID).to_string_lossy().into_owned();
        let mut home = bot(&json!({"cwd": own, "projects": [a]}));
        settle(&mut home, None).unwrap();
        assert_eq!((home.cwd, home.projects), (own, vec![a.clone()]), "its own folder stays");

        let mut group = bot(&json!({"kind": "group", "cwd": b, "projects": [a, a]}));
        settle(&mut group, None).unwrap();
        assert_eq!(group.projects, vec![a.clone()], "a group keeps its validated workspace folder");

        let mut group_multi = bot(&json!({"kind": "group", "cwd": "", "projects": [a, b]}));
        assert!(settle(&mut group_multi, None).is_err(), "a group accepts at most one workspace folder");

        let mut group_sys = bot(&json!({"kind": "group", "cwd": "", "projects": ["/etc"]}));
        assert!(settle(&mut group_sys, None).is_err(), "a group rejects system directories");

        let mut plain = bot(&json!({"plain": true, "hidden": true, "cwd": a}));
        settle(&mut plain, None).unwrap();
        assert_eq!((plain.cwd, plain.projects.len()), (a, 0), "the box of threads without a bot keeps its folder");
    }

    #[test]
    fn shared_folders_are_kept_to_the_projects_and_stay_inside_them() {
        let (a, gone) = (folder(), "/no/longer/a/project".to_owned());
        let shared = |names: serde_json::Value| {
            let mut map = serde_json::Map::new();
            map.insert(a.clone(), names);
            map
        };
        let mut lists = shared(json!(["node_modules", "./node_modules", "node_modules/", ".cache/pip"]));
        lists.insert(gone, json!(["x"]));
        let mut cfg = bot(&json!({"projects": [a], "sharedFolders": lists}));
        settle(&mut cfg, None).unwrap();
        assert_eq!(cfg.shared_folders.len(), 1, "a project taken off takes its list");
        assert_eq!(cfg.shared_folders[&a], ["node_modules", ".cache/pip"]);
        for bad in ["../up", "/abs", "a/../../b", ""] {
            let mut cfg = bot(&json!({"projects": [a], "sharedFolders": shared(json!([bad]))}));
            assert!(settle(&mut cfg, None).is_err(), "{bad}");
        }
        let mut group = bot(&json!({"kind": "group", "cwd": "", "sharedFolders": shared(json!(["x"]))}));
        settle(&mut group, None).unwrap();
        assert!(group.shared_folders.is_empty());
    }

    #[test]
    fn an_unchanged_cwd_isnt_taken_in_on_an_edit() {
        let a = folder();
        let stored = bot(&json!({"cwd": a}));
        let mut cfg = stored.clone();
        cfg.name = "b".into();
        settle(&mut cfg, Some(&stored)).unwrap();
        assert_eq!((cfg.cwd, cfg.projects.len()), (a, 0), "the migration moves it, not any save");
    }

    #[test]
    fn a_new_project_must_exist_and_a_saved_one_that_went_stays() {
        let gone =
            std::env::temp_dir().join(format!("codync-gone-{}", uuid::Uuid::new_v4())).to_string_lossy().into_owned();
        let mut cfg = bot(&json!({"projects": [gone]}));
        assert!(settle(&mut cfg, None).unwrap_err().to_string().contains("does not exist"));
        let mut relative = bot(&json!({"projects": ["projects/x"]}));
        assert!(settle(&mut relative, None).unwrap_err().to_string().contains("full path"));

        let stored = bot(&json!({"projects": [gone]}));
        let mut edit = stored.clone();
        edit.description = "new".into();
        settle(&mut edit, Some(&stored)).unwrap();
        assert_eq!(edit.projects, vec![gone]);
    }

    #[test]
    fn dangerous_system_folders_are_rejected_as_workspaces() {
        for sys in [
            "/",
            "/etc",
            "/usr",
            "/bin",
            "/var",
            "/var/tmp",
            "/var/lib",
            "/private/etc",
            "/System",
            "/sbin",
            "/private/var",
            "/private/var/tmp",
        ] {
            if Path::new(sys).is_dir() {
                let mut group = bot(&json!({"kind": "group", "projects": [sys]}));
                assert!(settle(&mut group, None).is_err(), "group should reject {sys}");
                let mut agent = bot(&json!({"projects": [sys]}));
                assert!(settle(&mut agent, None).is_err(), "bot should reject {sys}");
            }
            assert!(crate::agent::workspace::is_dangerous_system_folder(Path::new(sys)), "flagged dangerous: {sys}");
        }
        for win in ["C:\\", "D:\\", "C:\\Windows", "C:\\Windows\\System32", "C:\\Users"] {
            assert!(
                crate::agent::workspace::is_dangerous_system_folder(Path::new(win)),
                "flagged dangerous on windows pattern: {win}"
            );
        }
        assert!(crate::agent::workspace::is_dangerous_system_folder(Path::new("/etc/ssh")));
        assert!(!crate::agent::workspace::is_dangerous_system_folder(Path::new(&folder())));
    }

    #[test]
    fn saved_dangerous_or_relative_projects_are_rechecked_and_rejected_on_save() {
        for bad in ["/var/tmp", "/var/lib", "/etc", "relative/path"] {
            let stored = bot(&json!({"projects": [bad]}));
            let mut edit = stored.clone();
            edit.description = "unrelated edit".into();
            assert!(
                settle(&mut edit, Some(&stored)).is_err(),
                "saved unsafe/invalid project {bad} must still be rejected on unrelated save"
            );

            let stored_group = bot(&json!({"kind": "group", "projects": [bad]}));
            let mut edit_group = stored_group.clone();
            edit_group.name = "Renamed Group".into();
            assert!(
                settle(&mut edit_group, Some(&stored_group)).is_err(),
                "saved unsafe/invalid group project {bad} must still be rejected on unrelated save"
            );
        }

        // Clearing or replacing a legacy unsafe path with a safe folder succeeds.
        let legacy = bot(&json!({"kind": "group", "projects": ["/var/tmp"]}));
        let mut cleared = legacy.clone();
        cleared.projects.clear();
        assert!(settle(&mut cleared, Some(&legacy)).is_ok());
    }
}
