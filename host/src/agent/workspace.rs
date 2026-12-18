//! Persistent, automatically allocated bot workspaces. A cwd is an execution
//! default, not an access boundary; explicit project folders remain opt-in.

use crate::service;
use crate::store::BotConfig;
use anyhow::{Context as _, Result};
use std::path::PathBuf;

pub fn path(id: &str) -> PathBuf {
    service::data_dir().join("bots").join(id).join("workspace")
}

/// The folder a workflow's chat works in by default, beside the bots' own: Codync keeps it.
pub fn workflow_path(id: &str) -> PathBuf {
    service::data_dir().join("workflows").join(id)
}

/// Whether `folder` is a workflow's default Codync-managed workspace (`workflows/<id>`).
pub fn is_workflow_folder(folder: &str) -> bool {
    is_direct_child_folder(&service::data_dir().join("workflows"), folder)
}

fn canonical_pair(anchor: &std::path::Path, folder: &str) -> Option<(PathBuf, PathBuf)> {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = std::path::Path::new(trimmed);
    if !candidate.is_absolute() && anchor.is_absolute() {
        return None;
    }
    Some((crate::concurrency::canonicalize_folder(anchor), crate::concurrency::canonicalize_folder(candidate)))
}

/// Whether `folder` resolves directly under `root` (one component deeper), rejecting empty paths, `.`, and `..`.
pub(crate) fn is_direct_child_folder(root: &std::path::Path, folder: &str) -> bool {
    canonical_pair(root, folder)
        .is_some_and(|(canon_root, canon)| canon.parent() == Some(canon_root.as_path()) && canon.file_name().is_some())
}

fn is_same_folder(target: &std::path::Path, cwd: &str) -> bool {
    canonical_pair(target, cwd).is_some_and(|(canon_target, canon)| canon == canon_target)
}

/// `cfg` is a bot working in its own folder.
pub fn is_managed(cfg: &BotConfig) -> bool {
    !cfg.is_thread() && own_folder(cfg).is_some()
}

/// The bot's own folder, when `cfg` works in it: the bot itself, or a thread of its that works there (not in a
/// worktree).
pub fn own_folder(cfg: &BotConfig) -> Option<PathBuf> {
    // A thread without a bot works in a folder of its own, unless the user picked one (`chat::work::plain`).
    if cfg.plain && cfg.is_thread() && crate::chat::work::plain::is_own_folder(&cfg.cwd) {
        return Some(PathBuf::from(cfg.cwd.trim()));
    }
    let dir = path(cfg.owner());
    (!cfg.is_group() && is_same_folder(&dir, &cfg.cwd)).then_some(dir)
}

/// Whether `cwd` is `cfg`'s (or its plain thread's) Codync-managed own folder (`bots/<owner>/workspace` or
/// `threads/<task>`).
pub fn is_own_folder_for(cfg: &BotConfig, cwd: &str) -> bool {
    if cfg.plain && crate::chat::work::plain::is_own_folder(cwd) {
        return true;
    }
    !cfg.is_group() && is_same_folder(&path(cfg.owner()), cwd)
}

/// Whether `cwd` is a Codync-managed bot/thread own folder or workflow workspace that allows concurrent turns
/// without same-folder serialization.
pub fn is_own_or_workflow_folder(cfg: &BotConfig, cwd: &str) -> bool {
    is_own_folder_for(cfg, cwd) || is_workflow_folder(cwd)
}

/// The bot's default project (its first), if it has one.
pub fn default_project(cfg: &BotConfig) -> Option<&str> {
    cfg.projects.first().map(String::as_str)
}

/// Whether `folder` is the full path of a folder that exists: one a project or a task may work in.
pub fn is_existing_folder(folder: &str) -> bool {
    let path = std::path::Path::new(folder);
    path.is_absolute() && path.is_dir()
}

fn normalize_lexical(trimmed: &str) -> String {
    if !trimmed.starts_with('/') {
        return trimmed.to_owned();
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() { "/".to_owned() } else { format!("/{}", parts.join("/")) }
}

fn is_var_subtree_dangerous(trimmed: &str, prefix: &str, whitelist_prefix: &str) -> bool {
    let in_var = trimmed == prefix || trimmed.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'));
    if !in_var {
        return false;
    }
    trimmed.strip_prefix(whitelist_prefix).is_none_or(str::is_empty)
}

/// Whether `path` points to a filesystem root or a critical OS/system folder that must never be bound as a workspace.
/// Note: `/var` and `/private/var` are blocked as entire subtrees, keeping an explicit whitelist only for macOS
/// per-user temp directories (`/var/folders/<...>` and `/private/var/folders/<...>`).
pub fn is_dangerous_system_folder(path: &std::path::Path) -> bool {
    const BLOCKED_SUBTREES: [&str; 12] = [
        "/etc",
        "/private/etc",
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/dev",
        "/proc",
        "/sys",
        "/boot",
        "/lib",
        "/lib64",
    ];
    const BLOCKED_EXACT: [&str; 3] = ["/private", "/Users", "/home"];

    let check_one = |p: &std::path::Path| -> bool {
        if p.parent().is_none() {
            return true;
        }
        let normalized = p.to_string_lossy().replace('\\', "/");
        let trimmed = normalized.strip_prefix("//?/").unwrap_or(&normalized);
        let trimmed = trimmed.trim_end_matches('/');
        if trimmed.is_empty() {
            return true;
        }
        let cleaned = normalize_lexical(trimmed);
        let trimmed = cleaned.as_str();
        if trimmed == "/" {
            return true;
        }
        if BLOCKED_SUBTREES
            .iter()
            .any(|prefix| trimmed == *prefix || trimmed.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/')))
        {
            return true;
        }
        if is_var_subtree_dangerous(trimmed, "/var", "/var/folders/")
            || is_var_subtree_dangerous(trimmed, "/private/var", "/private/var/folders/")
        {
            return true;
        }
        if BLOCKED_EXACT.contains(&trimmed) {
            return true;
        }
        let lower = trimmed.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let rest = normalize_lexical(&lower[2..]);
            let rest = rest.as_str();
            if rest.is_empty() || rest == "/" {
                return true;
            }
            for win_prefix in ["/windows", "/program files", "/program files (x86)"] {
                if rest == win_prefix || rest.strip_prefix(win_prefix).is_some_and(|r| r.starts_with('/')) {
                    return true;
                }
            }
            if rest == "/users" {
                return true;
            }
        }
        false
    };
    if check_one(path) {
        return true;
    }
    std::fs::canonicalize(path).is_ok_and(|canon| check_one(&canon))
}

/// Validates that `folder` is a full (absolute) path and not a dangerous system directory, even when it was already
/// saved in an older or migrated config and may no longer exist on disk.
pub fn check_project_safety(folder: &str) -> Result<()> {
    let path = std::path::Path::new(folder);
    anyhow::ensure!(path.is_absolute(), "project folder does not exist or isn't a full path: {folder}");
    anyhow::ensure!(!is_dangerous_system_folder(path), "system folder cannot be used as a project workspace: {folder}");
    Ok(())
}

/// Validates a user-selected project workspace folder: must be an existing absolute directory and not a dangerous
/// system directory.
pub fn check_project_folder(folder: &str) -> Result<()> {
    anyhow::ensure!(is_existing_folder(folder), "project folder does not exist or isn't a full path: {folder}");
    check_project_safety(folder)
}

/// Where `cfg`'s code work happens: a thread's own folder, else the bot's default project, else its own folder.
pub fn work_folder(cfg: &BotConfig) -> &str {
    if cfg.is_thread() { &cfg.cwd } else { default_project(cfg).unwrap_or(&cfg.cwd) }
}

/// Called on a blocking thread before persisting a bot configuration.
/// Empty cwd opts into automatic allocation, including when editing a bot.
pub fn prepare(cfg: &mut BotConfig) -> Result<()> {
    if cfg.is_group() || !cfg.cwd.is_empty() {
        return Ok(());
    }
    // Only host-issued IDs may become directory components.
    uuid::Uuid::parse_str(&cfg.id).context("invalid bot workspace id")?;
    let dir = path(&cfg.id);
    std::fs::create_dir_all(&dir).context("creating bot workspace")?;
    cfg.cwd = dir.to_string_lossy().into_owned();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn var_subtrees_are_blocked_except_macos_per_user_temp_folders() {
        for blocked in [
            "/var",
            "/var/",
            "/var/tmp",
            "/var/tmp/sub",
            "/var/lib",
            "/var/lib/docker",
            "/var/spool",
            "/var/db",
            "/var/log",
            "/var/run",
            "/var/folders",
            "/var/folders/",
            "/var/folders/../tmp",
            "/var/folders/xx/../../tmp",
            "/private/var",
            "/private/var/tmp",
            "/private/var/lib",
            "/private/var/folders",
            "/private/var/folders/../tmp",
        ] {
            assert!(is_dangerous_system_folder(Path::new(blocked)), "expected dangerous: {blocked}");
        }

        for allowed in ["/var/folders/ab/cdef/T/codync-proj", "/private/var/folders/ab/cdef/T/codync-proj"] {
            assert!(!is_dangerous_system_folder(Path::new(allowed)), "expected allowed: {allowed}");
        }

        let dir = std::env::temp_dir().join(format!("codync-ws-safe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_dangerous_system_folder(&dir));
        assert!(check_project_folder(&dir.to_string_lossy()).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_resolving_into_var_tmp_or_var_lib_are_rejected() {
        let dir = std::env::temp_dir().join(format!("codync-ws-sym-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, target) in [("link-var-tmp", "/var/tmp"), ("link-var-lib", "/var/lib"), ("link-etc", "/etc")] {
            if !Path::new(target).is_dir() {
                continue;
            }
            let link = dir.join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert!(is_dangerous_system_folder(&link), "symlink to {target} should be flagged dangerous");
            assert!(check_project_folder(&link.to_string_lossy()).is_err(), "symlink to {target} should be rejected");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn own_and_workflow_folder_matching_normalizes_paths_and_rejects_traversal() {
        let bot_id = format!("ws-own-{}", uuid::Uuid::new_v4());
        let own_dir = path(&bot_id);
        let own_str = own_dir.to_string_lossy().into_owned();
        let cfg = crate::chat::calls::context::tests::bot(&bot_id, "OwnBot", &own_str);

        assert_eq!(own_folder(&cfg), Some(own_dir.clone()));
        assert!(is_managed(&cfg));
        assert!(is_own_folder_for(&cfg, &own_str));
        assert!(is_own_folder_for(&cfg, &format!("{own_str}/")));
        assert!(is_own_folder_for(&cfg, &format!("{own_str}/.")));
        assert!(is_own_or_workflow_folder(&cfg, &format!("{own_str}/")));

        assert!(!is_own_folder_for(&cfg, ""));
        assert!(!is_own_folder_for(&cfg, "   "));
        assert!(!is_own_folder_for(&cfg, "workspace"));
        assert!(!is_own_folder_for(&cfg, &format!("{own_str}/..")));
        assert!(!is_own_folder_for(&cfg, &format!("{own_str}/sub")));

        let mut trailing_cfg = cfg.clone();
        trailing_cfg.cwd = format!("{own_str}/");
        assert_eq!(own_folder(&trailing_cfg), Some(own_dir.clone()));

        let mut group_cfg = cfg.clone();
        group_cfg.id = format!("{}room", crate::store::GROUP_CHAT_PREFIX);
        assert!(own_folder(&group_cfg).is_none());
        assert!(!is_own_folder_for(&group_cfg, &own_str));

        let wf_root = service::data_dir().join("workflows");
        let wf_dir = workflow_path("wf-norm");
        let wf_str = wf_dir.to_string_lossy().into_owned();
        assert!(is_workflow_folder(&wf_str));
        assert!(is_workflow_folder(&format!("{wf_str}/")));
        assert!(is_workflow_folder(&format!("{wf_str}/.")));
        assert!(is_own_or_workflow_folder(&cfg, &wf_str));
        assert!(!is_workflow_folder(""));
        assert!(!is_workflow_folder("wf-norm"));
        assert!(!is_workflow_folder(&wf_root.to_string_lossy()));
        assert!(!is_workflow_folder(&format!("{}/.", wf_root.display())));
        assert!(!is_workflow_folder(&format!("{}/..", wf_root.display())));
        assert!(!is_workflow_folder(&format!("{wf_str}/..")));
        assert!(!is_workflow_folder(&format!("{wf_str}/nested")));

        let plain_task_id = uuid::Uuid::new_v4().to_string();
        let plain_dir = service::data_dir().join("threads").join(&plain_task_id);
        let plain_str = plain_dir.to_string_lossy().into_owned();
        assert!(crate::chat::work::plain::is_own_folder(&plain_str));
        assert!(crate::chat::work::plain::is_own_folder(&format!("{plain_str}/")));
        assert!(!crate::chat::work::plain::is_own_folder(&format!("{plain_str}/..")));
        assert!(!crate::chat::work::plain::is_own_folder(&format!("{plain_str}/sub")));

        #[cfg(target_os = "macos")]
        {
            let tmp_root = std::env::temp_dir().join(format!("codync-canon-{}", uuid::Uuid::new_v4()));
            let child = tmp_root.join("wf-1");
            std::fs::create_dir_all(&child).expect("mkdir canon test");
            let canon_root = tmp_root.canonicalize().expect("canon root");
            if let Ok(rel) = child.strip_prefix("/private") {
                let var_path = Path::new("/").join(rel);
                assert!(is_direct_child_folder(&canon_root, &var_path.to_string_lossy()));
            } else {
                let priv_path = Path::new("/private").join(child.strip_prefix("/").unwrap_or(&child));
                assert!(is_direct_child_folder(&canon_root, &priv_path.to_string_lossy()));
            }
            let _ = std::fs::remove_dir_all(&tmp_root);
        }
    }
}
