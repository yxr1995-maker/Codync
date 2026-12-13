//! Workspace isolation classification and canonical folder keys for the Same-Folder
//! Serialization Guard.

use std::path::{Component, Path, PathBuf};

/// Describes whether a task writes directly into a shared directory or is isolated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkIsolation {
    /// Pure chat, read-only plan threads, or tasks with no working directory.
    ReadOnlyOrChat,
    /// Task running inside an isolated git worktree of its own.
    GitWorktree,
    /// Task that may write directly in the given folder without worktree isolation.
    SharedFolder(PathBuf),
}

impl WorkIsolation {
    /// Builds a [`WorkIsolation`] from a task's optional working folder and flags.
    pub fn classify(cwd: Option<&str>, is_worktree: bool, read_only: bool) -> Self {
        if read_only {
            return Self::ReadOnlyOrChat;
        }
        if is_worktree {
            return Self::GitWorktree;
        }
        match cwd.map(str::trim).filter(|p| !p.is_empty()) {
            Some(dir) => Self::SharedFolder(PathBuf::from(dir)),
            None => Self::ReadOnlyOrChat,
        }
    }

    /// Returns the canonicalized folder lock key when serialization is required, or `None` when
    /// the task can run concurrently with any folder.
    pub fn shared_folder_key(&self) -> Option<PathBuf> {
        match self {
            Self::ReadOnlyOrChat | Self::GitWorktree => None,
            Self::SharedFolder(path) => {
                if path.as_os_str().is_empty() {
                    None
                } else {
                    Some(canonicalize_folder(path))
                }
            }
        }
    }
}

/// Normalizes a folder path to a canonical key so equivalent paths (symlinks, `.` / `..`,
/// trailing slashes) map to the same serialization lock.
pub fn canonicalize_folder(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if let Ok(canon) = dunce::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_relative() {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    } else {
        path.to_path_buf()
    };
    let lexical = normalize_lexical_path(&abs);
    if let Ok(canon) = dunce::canonicalize(&lexical) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = lexical.as_path();
    while let Some(name) = cur.file_name() {
        let Some(parent) = cur.parent() else { break };
        tail.push(name.to_os_string());
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon) = dunce::canonicalize(parent) {
            let mut joined = canon;
            for seg in tail.into_iter().rev() {
                joined.push(seg);
            }
            return joined;
        }
        cur = parent;
    }
    lexical
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                None | Some(Component::ParentDir | Component::CurDir) => out.push(comp.as_os_str()),
            },
        }
    }
    out
}
