//! The policy a sandboxed agent runs under: for a plan thread or a side question nothing of the user's writable, for
//! an outside app's thread its own folder; the agent's own footprint (`codync_agent::footprint`), and Codync's lock and
//! hide lists.

use super::Profile;
use crate::store::BotConfig;
use codync_agent::footprint;
use codync_sandbox::{EnvFilter, Network, Policy};
use std::path::{Path, PathBuf};

/// Container daemons' sockets: reaching one runs anything as the daemon (root), outside the sandbox. Hiding them
/// keeps them out of reach on macOS and with bubblewrap; Landlock can't (`codync_sandbox` says so). Unix only: Docker on
/// Windows listens on a named pipe, which MXC doesn't limit by path.
#[cfg(unix)]
const DAEMON_SOCKETS: &[&str] =
    &["/var/run/docker.sock", "/run/docker.sock", "/run/containerd/containerd.sock", "/run/podman/podman.sock"];

/// The same under the home.
const HOME_DAEMON_SOCKETS: &[&str] = &[".colima", ".orbstack/run", ".lima"];

/// Credentials no sandboxed agent reads, under the home.
const CREDENTIALS: &[&str] = &[
    ".ssh",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".kube",
    ".docker",
    ".config/gh",
    ".config/hub",
    ".netrc",
    ".git-credentials",
    ".gnupg",
    ".npmrc",
    ".pypirc",
    ".cargo/credentials.toml",
    ".terraform.d",
    ".config/op",
    ".password-store",
    // Browsers: sessions and saved passwords.
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Firefox",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Arc",
    "Library/Cookies",
    "Library/Safari",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    ".mozilla",
    "AppData/Local/Google/Chrome/User Data",
    "AppData/Local/Microsoft/Edge/User Data",
    "AppData/Local/BraveSoftware",
    "AppData/Roaming/Mozilla/Firefox",
    // Windows' GitHub CLI.
    "AppData/Roaming/GitHub CLI",
];

/// Shell startup files, under the home: hidden, not only locked. They often hold API keys in plain text (a security
/// audit found one in `~/.zshrc`), and the agent never needs them to start: the host reads the login shell's `PATH`
/// outside the sandbox (`codync_agent::backends::hydrate_path`) and every agent inherits it, and an agent's sign-in is
/// in its launch environment. A shell that can't read one starts without it: zsh silently, bash with one line
/// ("Operation not permitted" under Seatbelt, "Permission denied" under Landlock), PowerShell without its profile;
/// bubblewrap shows it empty. Measured with `zsh -lic` and `bash -lic`: the user's tools resolve the same. A hidden
/// path can't be written either, so they stay as locked as before. What the agent loses: the user's aliases and
/// functions, and variables only an rc file sets.
const SHELL_RC: &[&str] = &[
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".profile",
    ".config/fish",
    // Where zsh users usually point `ZDOTDIR` (XDG): a host started by the service manager doesn't see a `ZDOTDIR` an
    // rc file sets, so this one is hidden whatever the host's environment says.
    ".config/zsh",
    // PowerShell's profiles (`$PROFILE`): the files only, its modules stay readable.
    "Documents/PowerShell/profile.ps1",
    "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
    "Documents/WindowsPowerShell/profile.ps1",
    "Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1",
];

/// Where `SHELL_RC` is: under `home`, PowerShell's profiles also under the real Documents folder `documents` (`OneDrive`
/// can move it out of the home), zsh's files also under `zdotdir` (`ZDOTDIR`) when set.
fn shell_rc(home: &Path, documents: Option<PathBuf>, zdotdir: Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = SHELL_RC.iter().map(|p| home.join(p)).collect();
    if let Some(documents) = documents {
        files.extend(SHELL_RC.iter().filter_map(|p| p.strip_prefix("Documents/")).map(|p| documents.join(p)));
    }
    if let Some(zdotdir) = zdotdir.map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        files.extend(SHELL_RC.iter().filter(|p| p.starts_with(".z")).map(|p| zdotdir.join(p)));
    }
    files.sort();
    files.dedup();
    files
}

/// The user's runtime folders, hidden whole: their sockets are the session's services (its bus, keyrings, agents,
/// container daemons), which no sandboxed agent needs. `XDG_RUNTIME_DIR`, and on Linux `/run/user/<uid>` where a
/// service manager left it unset; only those that exist, since bubblewrap covers a missing one's parent (`/run`, with
/// the resolver's files).
pub(crate) fn runtime_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).into_iter().collect();
    #[cfg(target_os = "linux")]
    {
        let run = user_run_dir();
        if !dirs.contains(&run) {
            dirs.push(run);
        }
    }
    dirs.retain(|dir| dir.is_dir());
    dirs
}

/// `/run/user/<uid>`: where the service manager puts this user's runtime folder.
#[cfg(target_os = "linux")]
fn user_run_dir() -> PathBuf {
    // SAFETY: getuid only reads this process's user.
    PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
}

/// In `.ssh`: what `ssh` and `git` read to check a host, never a key.
const SSH_READABLE: &[&str] = &[".ssh/known_hosts", ".ssh/config"];

/// In Codync's data folder: what a regular agent's process runs or reads (Codync's Node, the agents it installed, its
/// shims and skills, `/side`'s folder). The token, the database and other bots' folders stay hidden.
const DATA_READABLE: &[&str] = &["agents", "node", "opencode", "shims", "skills", "pi", "background"];

/// A delegation gets only installed executables and runtime shims; no shared skills, side folders or background state.
const DELEGATION_DATA_READABLE: &[&str] = &["agents", "node", "shims"];

/// Non-secret process environment needed to start tools in addition to the variables explicitly passed to the agent.
const DELEGATION_ENV: &[&str] = &[
    "PATH",
    "LANG",
    "LC_*",
    "TMPDIR",
    "TMP",
    "TEMP",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "__CF_USER_TEXT_ENCODING",
];

/// Launch variables a delegation may keep besides its own sign-in: the validated per-run paths, and the flags that
/// turn off the agent's own memory and updater. Any other variable from the host or the launch environment is
/// dropped.
const DELEGATION_LAUNCH_ENV: &[&str] = &[
    "HOME",
    "CLAUDE_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "npm_config_cache",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
    "CODEBUDDY_DISABLE_AUTO_MEMORY",
    "CODYNC_AGENT_OUTER_SANDBOX",
    "DISABLE_AUTOUPDATER",
];

const DELEGATION_SIGN_IN_PREFIX: &str = "ANTHROPIC_";

fn plain_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The environment a delegation inherits: non-secret runtime basics, and only those launch variables in `env` that
/// are its validated per-run paths, its own sign-in, or a controlled flag. Everything else, inherited or explicitly
/// passed, is dropped. `isolated` is false when the per-run paths didn't validate: then no launch variable is kept.
fn delegation_env(env: &[(String, String)], isolated: bool) -> EnvFilter {
    let mut keep: Vec<String> = DELEGATION_ENV.iter().map(|name| (*name).to_owned()).collect();
    if isolated {
        for (name, _) in env {
            if !plain_env_name(name) {
                continue;
            }
            let upper = name.to_ascii_uppercase();
            let allowed = DELEGATION_LAUNCH_ENV.iter().any(|allowed| (*allowed).eq_ignore_ascii_case(&upper))
                || upper.starts_with(DELEGATION_SIGN_IN_PREFIX);
            if allowed && !keep.iter().any(|kept| kept.eq_ignore_ascii_case(&upper)) {
                keep.push(name.clone());
            }
        }
    }
    EnvFilter { drop: vec!["*".into()], keep }
}

#[derive(Clone, Debug)]
pub(crate) struct DelegationDirs {
    pub(crate) workspace: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) state: PathBuf,
    pub(crate) npm_cache: PathBuf,
}

/// The exact per-request folders a delegation may reopen under Codync's otherwise-hidden data directory.
pub(crate) fn delegation_dirs(cfg: &BotConfig, env: &[(String, String)]) -> Option<DelegationDirs> {
    let data = crate::service::data_dir();
    delegation_dirs_under(&data, Path::new(&cfg.cwd), env)
}

fn delegation_dirs_under(data: &Path, workspace: &Path, env: &[(String, String)]) -> Option<DelegationDirs> {
    let value = |key: &str| env.iter().find(|(name, _)| name == key).map(|(_, value)| PathBuf::from(value));
    let state = value("CLAUDE_CONFIG_DIR")?.canonicalize().ok()?;
    let workspace = workspace.canonicalize().ok()?;
    let home = value("HOME")?.canonicalize().ok()?;
    let npm_cache = real(&value("npm_config_cache")?);
    let root = state.parent()?;
    if root.parent()? != data.canonicalize().ok()?.join("delegation")
        || workspace != root.join("workspace")
        || home != root.join("home")
        || state != root.join("state")
        || npm_cache != state.join("npm-cache")
    {
        return None;
    }
    for (key, leaf) in
        [("XDG_CONFIG_HOME", "xdg-config"), ("XDG_CACHE_HOME", "xdg-cache"), ("XDG_STATE_HOME", "xdg-state")]
    {
        if let Some(path) = value(key) {
            if real(&path) != state.join(leaf) {
                return None;
            }
        }
    }
    Some(DelegationDirs { workspace, home, state, npm_cache })
}

/// The policy `cfg`'s agent runs under with `profile`, started with launch environment `env` (the variables Codync
/// sets for it, which are kept even when they look like secrets: they are its sign-in). Read only but for the agent's
/// own state, and for an outside app's thread its folder (with what runs later locked in it).
/// `original`: the user's folder a throwaway copy was made from, hidden: the agent works on the copy, and the
/// original is in a temporary folder the sandbox leaves writable.
pub(crate) fn build(profile: Profile, cfg: &BotConfig, env: &[(String, String)], original: Option<&Path>) -> Policy {
    build_under(&crate::service::data_dir(), &dirs::home_dir().unwrap_or_default(), profile, cfg, env, original)
}

/// [`build`] against explicit Codync data and user home folders: lets tests use a fresh fixture without touching the
/// real data directory or home.
fn build_under(
    data: &Path,
    home: &Path,
    profile: Profile,
    cfg: &BotConfig,
    env: &[(String, String)],
    original: Option<&Path>,
) -> Policy {
    let delegation_dirs =
        if profile == Profile::Delegation { delegation_dirs_under(data, Path::new(&cfg.cwd), env) } else { None };
    let agent = footprint::footprint(&cfg.backend, env);
    let mut policy = Policy::read_only();
    policy.network = Network::On;
    policy.keyring = profile != Profile::Delegation && agent.keyring;
    policy.env = if profile == Profile::Delegation {
        delegation_env(env, delegation_dirs.is_some())
    } else {
        EnvFilter::secrets()
            .keeping(env.iter().map(|(k, _)| k.clone()))
            .keeping(agent.sign_in.iter().map(|name| (*name).to_owned()))
    };

    if profile == Profile::Delegation {
        if let Some(dirs) = &delegation_dirs {
            policy.writable.extend([
                dirs.workspace.clone(),
                dirs.home.clone(),
                dirs.state.clone(),
                dirs.npm_cache.clone(),
            ]);
        }
    } else {
        policy.writable.extend(writable_roots(&cfg.backend, env, profile));
    }
    if profile != Profile::Delegation {
        policy.locked.extend(agent.locked);
        // A shell rc file is hidden instead (`SHELL_RC`).
        policy.locked.extend(footprint::HOME_LOCKED.iter().filter(|p| !SHELL_RC.contains(p)).map(|p| home.join(p)));
    }

    policy.hidden.push(data.to_path_buf());
    if profile == Profile::Delegation && !home.as_os_str().is_empty() {
        policy.hidden.push(home.to_path_buf());
    }
    if let Some(original) = original {
        policy.hidden.push(original.to_path_buf());
    }
    policy.hidden.extend(CREDENTIALS.iter().map(|p| home.join(p)));
    policy.hidden.extend(shell_rc(home, dirs::document_dir(), std::env::var_os("ZDOTDIR")));
    // Other agents' logins: a plan thread on one agent never reads another's.
    policy.hidden.extend(footprint::others_credentials(&cfg.backend, &agent.state));
    #[cfg(unix)]
    policy.hidden.extend(DAEMON_SOCKETS.iter().map(PathBuf::from));
    policy.hidden.extend(HOME_DAEMON_SOCKETS.iter().map(|p| home.join(p)));
    policy.hidden.extend(runtime_dirs());
    if profile != Profile::Delegation {
        policy.readable.extend(SSH_READABLE.iter().map(|p| home.join(p)));
    }
    if profile == Profile::Delegation {
        let Some(dirs) = delegation_dirs else { return policy };
        policy.readable.extend(DELEGATION_DATA_READABLE.iter().map(|p| data.join(p)));
        policy.readable.extend([dirs.workspace, dirs.home, dirs.state, dirs.npm_cache]);
    } else {
        policy.readable.extend(DATA_READABLE.iter().map(|p| data.join(p)));
    }
    if let Ok(exe) = std::env::current_exe() {
        policy.readable.push(exe);
    }
    // A plan thread reads its bot's memory and its own folder (a thread's worktree is in the data folder).
    // A delegation's workspace is its only readable root; never reveal the shared memory folder or the recipient's
    // regular bot workspace to its temporary agent.
    if profile != Profile::Delegation {
        policy.readable.push(PathBuf::from(&cfg.cwd));
        policy.readable.push(data.join("bots").join(cfg.owner()));
        policy.readable.push(data.join("shared-memory"));
    }
    let cwd = PathBuf::from(&cfg.cwd);
    let git = if profile == Profile::Delegation { None } else { git_dir(&cwd) };
    policy.readable.extend(git.clone());
    if profile == Profile::AppThread {
        // Its folder, and the `.git` its commits go to (a worktree's is a file, its common one elsewhere); what git,
        // editors and agents run from them stays locked, each submodule's hooks and config (`modules`) too.
        // A `.git` file (or none) names where its commits go: locked, so the next start reads the one git wrote.
        let dot_git = cwd.join(".git");
        policy.locked.extend(footprint::project_locked(&cwd).into_iter().filter(|p| !p.starts_with(&dot_git)));
        if !dot_git.is_dir() {
            policy.locked.push(dot_git);
        }
        if let Some(git) = git {
            policy.locked.extend(footprint::project_locked(&git));
            policy.locked.push(git.join("modules"));
            policy.writable.push(git);
        }
        policy.writable.push(cwd);
    }
    policy
}

/// Locks in `policy` what the git config of the repository at `cwd` names that git runs or reads later outside the
/// sandbox, where the agent could write it: its hooks folder (`core.hooksPath`, which may be any folder), the config
/// files it reads, the files they include and its worktree config (`super::git_config`). A hooks folder that holds a
/// writable root (`core.hooksPath = .`) gets each hook locked instead of the whole folder. A path git names through
/// a symlink is locked where the link is too (`Policy::locked`), so it can't be swapped for a folder of the agent's.
pub(crate) fn lock_git(policy: &mut Policy, cwd: &Path) -> Result<(), super::GitConfigUnread> {
    let named = super::git_config::named(cwd).map_err(super::GitConfigUnread)?;
    let roots: Vec<PathBuf> = policy.writable.iter().map(|root| real(root)).collect();
    let writable = |path: &Path| roots.iter().any(|root| path.starts_with(root));
    let mut locks = Vec::new();
    for hooks in named.hooks {
        let real_hooks = real(&hooks);
        if roots.iter().any(|root| root.starts_with(&real_hooks)) {
            locks
                .extend(super::git_config::HOOKS.iter().flat_map(|hook| hook_files(hook)).map(|name| hooks.join(name)));
        } else {
            locks.push(hooks);
        }
    }
    locks.extend(named.files);
    for path in locks {
        // Where it is, and where it is named (a symlink there, which `codync_sandbox` locks as well).
        let named_at = path.parent().map(|above| real(above).join(path.file_name().unwrap_or_default()));
        if writable(&real(&path)) || named_at.is_some_and(|at| writable(&at)) {
            policy.locked.push(path);
        }
    }
    policy.locked.sort();
    policy.locked.dedup();
    Ok(())
}

/// How many of `paths` (locked paths put back) the git config of the repository at `cwd` names: inside its hooks
/// folder, or one of its config files. None when that config can't be read.
pub(crate) fn named_by_git(cwd: &Path, paths: &[PathBuf]) -> usize {
    let Ok(named) = super::git_config::named(cwd) else { return 0 };
    let hooks: Vec<PathBuf> = named.hooks.iter().map(|hooks| real(hooks)).collect();
    let files: Vec<PathBuf> = named.files.iter().map(|file| real(file)).collect();
    paths.iter().filter(|path| hooks.iter().any(|h| path.starts_with(h)) || files.contains(path)).count()
}

/// The files git may run for `hook`: Git for Windows also runs `<hook>.exe`.
fn hook_files(hook: &str) -> impl Iterator<Item = String> {
    std::iter::once(hook.to_owned()).chain(cfg!(windows).then(|| format!("{hook}.exe")))
}

/// `path` with links resolved as far as it exists, the rest appended as named.
fn real(path: &Path) -> PathBuf {
    for above in path.ancestors() {
        if let (Ok(found), Ok(rest)) = (above.canonicalize(), path.strip_prefix(above)) {
            return if rest.as_os_str().is_empty() { found } else { found.join(rest) };
        }
    }
    path.to_path_buf()
}

/// The folders agent `backend` may write under the plan sandbox, besides the temporary folders: its own state and the
/// sandbox's npm cache.
pub(crate) fn writable_roots(backend: &str, env: &[(String, String)], profile: Profile) -> Vec<PathBuf> {
    let mut roots = if profile == Profile::Delegation {
        let Some(dirs) = delegation_dirs_from_env(env) else { return Vec::new() };
        vec![dirs.workspace, dirs.home, dirs.state, dirs.npm_cache]
    } else {
        footprint::footprint(backend, env).state
    };
    if profile != Profile::Delegation {
        roots.push(npm_cache());
    }
    roots
}

fn delegation_dirs_from_env(env: &[(String, String)]) -> Option<DelegationDirs> {
    let value = |key: &str| env.iter().find(|(name, _)| name == key).map(|(_, value)| PathBuf::from(value));
    let state = value("CLAUDE_CONFIG_DIR")?;
    let workspace = state.parent()?.join("workspace");
    let data = crate::service::data_dir();
    delegation_dirs_under(&data, &workspace, env)
}

/// The npm cache sandboxed agents use (`npm_config_cache`), so `npx` can start an agent or an MCP server inside: never
/// the user's `~/.npm`, where a package planted from inside would run outside later.
pub(crate) fn npm_cache() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("codync-sandbox-npm")
}

/// The git folder of the repository `dir` is in, where its commits, index and hooks go: the `.git` folder in `dir` or
/// the nearest folder above it that has one, or where that `.git` is a file (`gitdir: <dir>`) the folder it names: a
/// submodule's own (`<parent>/.git/modules/<name>`), or a worktree's common one (named by `<gitdir>/commondir`). A `.git`
/// file is written from inside `dir`: the folder it names counts only outside `dir` and where it names that file's
/// folder back (a worktree's `gitdir`, a submodule's `core.worktree`), else `None`.
fn git_dir(dir: &Path) -> Option<PathBuf> {
    let (top, dot_git) = dir.ancestors().map(|a| (a, a.join(".git"))).find(|(_, git)| git.exists())?;
    if dot_git.is_dir() {
        return dot_git.canonicalize().ok();
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = top.join(text.strip_prefix("gitdir:")?.trim()).canonicalize().ok()?;
    let (top, dot_git) = (top.canonicalize().ok()?, dot_git.canonicalize().ok()?);
    if gitdir.starts_with(dir.canonicalize().ok()?) {
        return None;
    }
    let names = |file: &str, line: Option<&str>| {
        let text = std::fs::read_to_string(gitdir.join(file)).ok()?;
        let named = match line {
            None => text.trim(),
            Some(key) => text.lines().find_map(|l| l.trim().strip_prefix(key)?.trim_start().strip_prefix('='))?.trim(),
        };
        gitdir.join(named).canonicalize().ok()
    };
    if gitdir.join("commondir").is_file() {
        (names("gitdir", None)? == dot_git).then_some(())?;
        // `commondir` is in the common folder an app's thread writes: it counts only where it names the folder that
        // holds this one (`<common>/worktrees/<name>`, as git writes it) and that is a git folder.
        let common = names("commondir", None)?;
        (gitdir.parent() == Some(&common.join("worktrees")) && common.join("HEAD").is_file()).then_some(common)
    } else {
        (names("config", Some("worktree"))? == top).then_some(gitdir.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("codync-sandbox-policy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn an_agent_signed_in_through_the_keyring_keeps_it_in_reach() {
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", "/Users/me/project");
        cfg.backend = "codex".into();
        assert!(build(Profile::PlanReadOnly, &cfg, &[], None).keyring, "its login may be in the keyring");
        cfg.backend = "claude".into();
        assert!(!build(Profile::PlanReadOnly, &cfg, &[], None).keyring, "a file on Linux: the bus stays out of reach");
    }

    #[test]
    fn a_plan_thread_writes_nothing_of_the_users_and_reads_no_secrets() {
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", "/Users/me/project");
        cfg.backend = "claude".into();
        cfg.plan = true;
        let original = std::env::temp_dir().join("original");
        let policy = build(Profile::PlanReadOnly, &cfg, &[("ANTHROPIC_API_KEY".into(), "sk".into())], Some(&original));
        assert!(policy.hidden.contains(&original), "a copy's original stays out of reach");
        let npm = npm_cache();
        assert!(policy.writable.contains(&npm), "npx starts inside, on a cache of its own");
        assert!(!npm.ends_with(".npm"), "never the user's npm cache");
        let home = dirs::home_dir().unwrap();
        assert!(!policy.writable.contains(&PathBuf::from("/Users/me/project")));
        assert!(policy.writable.contains(&home.join(".claude")));
        assert!(policy.locked.contains(&home.join(".claude/settings.json")));
        assert!(policy.hidden.contains(&home.join(".zshrc")), "rc files often hold API keys in plain text");
        assert!(!policy.locked.contains(&home.join(".zshrc")), "a lock would bind it back readable under bubblewrap");
        assert!(policy.locked.contains(&home.join(".gitconfig")), "git reads it: locked, not hidden");
        let relative: Vec<_> =
            policy.hidden.iter().chain(&policy.locked).chain(&policy.writable).filter(|p| !p.is_absolute()).collect();
        assert!(relative.is_empty(), "{relative:?}");
        assert!(policy.hidden.contains(&crate::service::data_dir()));
        assert!(policy.hidden.contains(&home.join(".ssh")));
        assert!(policy.hidden.contains(&home.join(".codex/auth.json")), "another agent's login");
        assert!(!policy.hidden.contains(&home.join(".claude/.credentials.json")), "its own");
        #[cfg(unix)]
        assert!(policy.hidden.contains(&PathBuf::from("/var/run/docker.sock")), "a container daemon is root");
        #[cfg(target_os = "linux")]
        {
            let runtime = user_run_dir();
            assert!(!runtime.is_dir() || policy.hidden.contains(&runtime), "the session's services stay out of reach");
        }
        assert!(!policy.env.drops("ANTHROPIC_API_KEY".as_ref()), "its own sign-in stays");
        assert!(policy.env.drops("GITHUB_TOKEN".as_ref()));
    }

    #[test]
    fn an_apps_thread_writes_its_own_folder_and_never_reads_codyncs_data() {
        let root = scratch("app-thread");
        let common = root.join("repo/.git");
        std::fs::create_dir_all(common.join("worktrees/t1")).unwrap();
        std::fs::write(common.join("worktrees/t1/commondir"), "../..\n").unwrap();
        std::fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let worktree = root.join("t1");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", common.join("worktrees/t1").display())).unwrap();
        std::fs::write(common.join("worktrees/t1/gitdir"), format!("{}\n", worktree.join(".git").display())).unwrap();
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", &worktree.to_string_lossy());
        cfg.backend = "claude".into();
        let policy = build(Profile::AppThread, &cfg, &[], None);
        assert!(policy.writable.contains(&worktree), "its folder");
        assert!(policy.writable.contains(&common), "where its commits go");
        assert!(locks(&policy, &worktree.join(".claude")));
        assert!(locks(&policy, &worktree.join(".git")), "its `.git` file names where its commits go");
        assert!(policy.locked.contains(&common.join("hooks")) && policy.locked.contains(&common.join("config")));
        assert!(policy.locked.contains(&common.join("modules")), "a submodule's own hooks");
        // Where the kernel can't keep them read only (Landlock, Windows), the project's locks are copied before the
        // agent starts.
        let project: Vec<_> = policy.locked.iter().filter(|l| l.starts_with(&root)).cloned().collect();
        codync_sandbox::Snapshot::take(&project, &policy.writable).expect("its locks can be copied");
        assert!(policy.hidden.contains(&crate::service::data_dir()), "the host's token stays out of reach");
        let plan = build(Profile::PlanReadOnly, &cfg, &[], None);
        assert!(!plan.writable.contains(&worktree), "a plan thread's stays read only");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Runs git in `dir` for a test, with no hooks and a fixed author.
    fn git(dir: &Path, args: &[&str]) {
        let out = crate::git::blocking_command(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn app_thread(dir: &Path) -> Policy {
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", &dir.to_string_lossy());
        cfg.backend = "claude".into();
        let mut policy = build(Profile::AppThread, &cfg, &[], None);
        lock_git(&mut policy, dir).expect("its git config reads");
        policy
    }

    /// Whether `policy` locks `path`, both resolved: git names a folder in its own form (Windows: the long name,
    /// with `/`), not always the one the test made it by.
    fn locks(policy: &Policy, path: &Path) -> bool {
        policy.locked.iter().any(|locked| real(locked) == real(path))
    }

    #[test]
    fn the_hooks_folder_and_config_files_a_repositorys_config_names_are_locked() {
        let root = scratch("hooks-path");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "core.hooksPath", ".githooks"]);
        git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        git(&repo, &["config", "include.path", "shared.cfg"]);
        git(&repo, &["config", "includeIf.onbranch:never.path", "../later.cfg"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let policy = app_thread(&repo);
        assert!(locks(&policy, &repo.join(".githooks")), "named, not made yet: {:?}", policy.locked);
        assert!(locks(&policy, &repo.join(".git/shared.cfg")), "an include, beside the file naming it");
        assert!(locks(&policy, &repo.join("later.cfg")), "an include that doesn't apply yet");
        assert!(locks(&policy, &repo.join(".git/config.worktree")));

        // A linked worktree: its own config, and a relative hooks folder in its own checkout.
        git(&repo, &["worktree", "add", "-q", "../wt"]);
        let worktree = root.join("wt");
        let policy = app_thread(&worktree);
        assert!(locks(&policy, &worktree.join(".githooks")));
        assert!(locks(&policy, &repo.join(".git/worktrees/wt/config.worktree")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_hooks_folder_that_is_the_project_locks_each_hook_not_the_project() {
        let root = scratch("hooks-dot");
        git(&root, &["init", "-q"]);
        git(&root, &["config", "core.hooksPath", "."]);
        let policy = app_thread(&root);
        assert!(locks(&policy, &root.join("pre-commit")) && locks(&policy, &root.join("post-checkout")));
        assert!(!locks(&policy, &root), "the project stays writable");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_hooks_folder_nothing_in_the_sandbox_writes_isnt_locked() {
        let root = scratch("hooks-outside");
        git(&root, &["init", "-q"]);
        git(&root, &["config", "core.hooksPath", "/usr/codync-hooks"]);
        let policy = app_thread(&root);
        assert!(!policy.locked.iter().any(|p| p.starts_with("/usr")), "read only already");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn shell_rc_files_are_hidden_where_the_shell_really_reads_them() {
        let home = std::env::temp_dir().join("home");
        let onedrive = home.join("OneDrive/Documents");
        let zdotdir = home.join(".config/zsh");
        let files = shell_rc(&home, Some(onedrive.clone()), Some(zdotdir.clone().into()));
        assert!(files.contains(&home.join(".zshrc")));
        assert!(shell_rc(&home, None, None).contains(&home.join(".config/zsh")), "ZDOTDIR's usual place, unset");
        assert!(
            files.contains(&onedrive.join("PowerShell/Microsoft.PowerShell_profile.ps1")),
            "a redirected Documents"
        );
        assert!(files.contains(&zdotdir.join(".zshrc")), "zsh reads its rc files from ZDOTDIR");
        assert!(!files.contains(&zdotdir.join(".bashrc")), "only zsh's");
        assert_eq!(
            shell_rc(&home, None, Some("relative".into())).len(),
            SHELL_RC.len(),
            "a relative ZDOTDIR is ignored"
        );
    }

    #[test]
    fn a_worktrees_common_git_folder_is_found_through_its_git_file() {
        let root = scratch("worktree");
        let common = root.join("repo/.git");
        std::fs::create_dir_all(common.join("worktrees/t1")).unwrap();
        std::fs::write(common.join("worktrees/t1/commondir"), "../..\n").unwrap();
        std::fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let tree = root.join("t1");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", common.join("worktrees/t1").display())).unwrap();
        assert_eq!(git_dir(&tree), None, "a worktree git doesn't name back");
        std::fs::write(common.join("worktrees/t1/gitdir"), "../../../../t1/.git\n").unwrap();
        assert_eq!(git_dir(&tree), Some(common.canonicalize().unwrap()));
        assert_eq!(git_dir(&root.join("repo")), Some(common.canonicalize().unwrap()), "a main checkout's own");
        // `commondir` sits in the common folder the thread may write: one rewritten to name another folder opens none.
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(common.join("worktrees/t1/commondir"), format!("{}\n", elsewhere.display())).unwrap();
        assert_eq!(git_dir(&tree), None, "only the folder that holds its `worktrees`");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_submodules_own_git_folder_is_where_its_commits_go() {
        let root = scratch("submodule");
        let module = root.join("repo/.git/modules/lib");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let tree = root.join("repo/lib");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: ../.git/modules/lib\n").unwrap();
        std::fs::write(module.join("config"), "[core]\n\tworktree = ../../../lib\n").unwrap();
        assert_eq!(git_dir(&tree), Some(module.clone()), "not the parent's `.git`, whose `modules` is locked");
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", &tree.to_string_lossy());
        cfg.backend = "claude".into();
        let policy = build(Profile::AppThread, &cfg, &[], None);
        assert!(policy.writable.contains(&module));
        assert!(policy.locked.contains(&module.join("hooks")) && policy.locked.contains(&module.join("config")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_git_file_written_from_inside_opens_no_folder_outside() {
        let root = scratch("planted");
        let outside = root.join("home");
        std::fs::create_dir_all(&outside).unwrap();
        let folder = root.join("project");
        std::fs::create_dir_all(folder.join("fake")).unwrap();
        std::fs::write(folder.join(".git"), format!("gitdir: {}\n", outside.display())).unwrap();
        assert_eq!(git_dir(&folder), None, "a folder that doesn't name it back");
        // One planted inside, naming it back, its common folder outside.
        std::fs::write(folder.join(".git"), "gitdir: fake\n").unwrap();
        std::fs::write(folder.join("fake/commondir"), format!("{}\n", outside.display())).unwrap();
        std::fs::write(folder.join("fake/gitdir"), format!("{}\n", folder.join(".git").display())).unwrap();
        assert_eq!(git_dir(&folder), None, "a git folder inside the thread's own");
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", &folder.to_string_lossy());
        cfg.backend = "claude".into();
        let policy = build(Profile::AppThread, &cfg, &[], None);
        assert!(!policy.writable.contains(&outside) && !policy.readable.contains(&outside));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_apps_thread_in_a_subfolder_commits_to_its_repository() {
        let root = scratch("subfolder");
        let git = root.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let folder = root.join("packages/app");
        std::fs::create_dir_all(&folder).unwrap();
        let mut cfg = crate::chat::calls::context::tests::bot("thread-1", "Mika", &folder.to_string_lossy());
        cfg.backend = "claude".into();
        let policy = build(Profile::AppThread, &cfg, &[], None);
        assert!(policy.writable.contains(&git), "the repository's `.git`, above its folder");
        assert!(policy.locked.contains(&git.join("hooks")) && policy.locked.contains(&git.join("config")));
        assert!(!policy.writable.contains(&root), "nothing else of the repository");
        assert!(policy.locked.contains(&folder.join(".git")), "no `.git` of its own planted for the next start");
        std::fs::remove_dir_all(&root).unwrap();
    }

    struct DelegationFixture {
        data: PathBuf,
        home: PathBuf,
        original: PathBuf,
        dirs: DelegationDirs,
        cfg: BotConfig,
        env: Vec<(String, String)>,
    }

    /// A fresh, unique fixture under the temp folder. Nothing is deleted: every test run gets its own folder and the
    /// policy is built against this fixture's synthetic data and home, never the real Codync data directory.
    fn delegation_fixture(label: &str) -> DelegationFixture {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root =
            std::env::temp_dir().join(format!("codync-delegation-policy-{label}-{}-{stamp}-{n}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let data = root.join("data");
        let home = root.join("home");
        let original = root.join("original");
        let run = data.join("delegation/req-1");
        let workspace = run.join("workspace");
        let private_home = run.join("home");
        let state = run.join("state");
        let npm_cache = state.join("npm-cache");
        for dir in [&home, &original, &workspace, &private_home, &state, &npm_cache] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for dir in [
            data.join("agents/claude/bin"),
            data.join("node/bin"),
            data.join("shims"),
            data.join("bots/other/workspace"),
            data.join("bots/b1/workspace"),
            data.join("shared-memory"),
            data.join("delegation/req-2/workspace"),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
        }
        std::fs::write(data.join("codync.db"), b"host database").unwrap();
        std::fs::write(data.join("bots/other/workspace/secret.txt"), b"other bot").unwrap();
        std::fs::write(data.join("bots/b1/workspace/notes.txt"), b"recipient workspace").unwrap();
        std::fs::write(data.join("shared-memory/private.md"), b"shared memory").unwrap();
        std::fs::write(data.join("delegation/req-2/workspace/secret.txt"), b"other request").unwrap();
        std::fs::write(original.join("project.txt"), b"original project").unwrap();
        std::fs::write(home.join("notes.txt"), b"real home").unwrap();

        let mut cfg = crate::chat::calls::context::tests::bot("b1", "Mika", &workspace.to_string_lossy());
        cfg.backend = "claude".into();
        let env = vec![
            ("HOME".to_owned(), private_home.to_string_lossy().into_owned()),
            ("CLAUDE_CONFIG_DIR".to_owned(), state.to_string_lossy().into_owned()),
            ("XDG_CONFIG_HOME".to_owned(), state.join("xdg-config").to_string_lossy().into_owned()),
            ("XDG_CACHE_HOME".to_owned(), state.join("xdg-cache").to_string_lossy().into_owned()),
            ("XDG_STATE_HOME".to_owned(), state.join("xdg-state").to_string_lossy().into_owned()),
            ("npm_config_cache".to_owned(), npm_cache.to_string_lossy().into_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "test-only-key".to_owned()),
            ("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), "test-only-token".to_owned()),
            ("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_owned(), "1".to_owned()),
            ("CODEBUDDY_DISABLE_AUTO_MEMORY".to_owned(), "1".to_owned()),
            ("CODYNC_AGENT_OUTER_SANDBOX".to_owned(), "1".to_owned()),
            ("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "must-drop".to_owned()),
            ("AWS_SECRET_ACCESS_KEY".to_owned(), "must-drop".to_owned()),
            ("RANDOM_PRIVATE_VAR".to_owned(), "must-drop".to_owned()),
            ("ANTHROPIC_*".to_owned(), "must-drop".to_owned()),
        ];
        let dirs = delegation_dirs_under(&data, &workspace, &env).expect("valid per-run paths");
        DelegationFixture { data, home, original, dirs, cfg, env }
    }

    #[test]
    fn a_delegation_policy_opens_only_its_per_run_folders_and_runtime() {
        let f = delegation_fixture("policy");
        let policy = build_under(&f.data, &f.home, Profile::Delegation, &f.cfg, &f.env, Some(&f.original));
        assert!(!policy.keyring);
        for dir in [&f.dirs.workspace, &f.dirs.home, &f.dirs.state, &f.dirs.npm_cache] {
            assert!(policy.writable.contains(dir), "writable {dir:?}");
            assert!(policy.readable.contains(dir), "readable {dir:?}");
            assert!(policy.reads(&dir.join("file")), "reads under {dir:?}");
        }
        // The runtime executables it needs under the hidden data folder stay readable.
        for path in [f.data.join("agents/claude/bin"), f.data.join("node/bin"), f.data.join("shims")] {
            assert!(policy.reads(&path), "runtime {path:?}");
        }
        // The real home, the data folder, its DB, memory, another bot and another request stay hidden.
        assert!(policy.hidden.contains(&f.home));
        assert!(policy.hidden.contains(&f.data));
        assert!(policy.hidden.contains(&f.original));
        for path in [
            f.home.join("notes.txt"),
            f.home.join(".ssh/id_rsa"),
            f.data.join("codync.db"),
            f.data.join("bots/other/workspace/secret.txt"),
            f.data.join("bots/b1/workspace/notes.txt"),
            f.data.join("shared-memory/private.md"),
            f.data.join("delegation/req-2/workspace/secret.txt"),
            f.original.join("project.txt"),
        ] {
            assert!(!policy.reads(&path), "must stay hidden: {path:?}");
        }
        // No broad root of the real home or the host data was reopened.
        assert!(!policy.readable.contains(&f.home));
        assert!(!policy.readable.contains(&f.data));
        assert!(!policy.readable.iter().any(|p| p == &f.data.join("bots")));
        assert!(!policy.readable.iter().any(|p| p == &f.data.join("shared-memory")));
        // The only writable paths besides the sandbox's temp folders are the four per-run folders.
        let expected = [&f.dirs.workspace, &f.dirs.home, &f.dirs.state, &f.dirs.npm_cache];
        let temp = codync_sandbox::temp_folders();
        let extra: Vec<_> = policy
            .writable
            .iter()
            .filter(|path| !expected.iter().any(|dir| *dir == *path) && !temp.iter().any(|dir| dir == *path))
            .collect();
        assert!(extra.is_empty(), "unexpected writable paths: {extra:?}");
    }

    #[test]
    fn a_delegation_keeps_only_its_own_sign_in_paths_and_runtime_environment() {
        let f = delegation_fixture("env");
        let policy = build_under(&f.data, &f.home, Profile::Delegation, &f.cfg, &f.env, None);
        for kept in [
            "PATH",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "HOME",
            "CLAUDE_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "npm_config_cache",
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CODEBUDDY_DISABLE_AUTO_MEMORY",
            "CODYNC_AGENT_OUTER_SANDBOX",
            "DISABLE_AUTOUPDATER",
        ] {
            assert!(!policy.env.drops(std::ffi::OsStr::new(kept)), "should keep {kept}");
        }
        for dropped in [
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "RANDOM_PRIVATE_VAR",
            "ANTHROPIC_SECRET_FROM_HOST",
            "OPENAI_API_KEY",
            "XDG_RUNTIME_DIR",
            "ANTHROPIC_*",
        ] {
            assert!(policy.env.drops(std::ffi::OsStr::new(dropped)), "should drop {dropped}");
        }
    }

    #[test]
    fn a_delegation_refuses_paths_that_are_not_its_own_and_reveals_nothing() {
        let f = delegation_fixture("invalid");
        let mut bad = f.env.clone();
        for (name, value) in &mut bad {
            if name == "HOME" {
                *value = f.home.to_string_lossy().into_owned();
            }
        }
        assert!(delegation_dirs_under(&f.data, &f.dirs.workspace, &bad).is_none());
        let policy = build_under(&f.data, &f.home, Profile::Delegation, &f.cfg, &bad, None);
        for dir in [&f.dirs.workspace, &f.dirs.home, &f.dirs.state, &f.dirs.npm_cache] {
            assert!(!policy.writable.contains(dir), "no writable {dir:?}");
            assert!(!policy.readable.contains(dir), "no readable {dir:?}");
        }
        assert!(policy.hidden.contains(&f.data) && policy.hidden.contains(&f.home));
        assert!(!policy.reads(&f.data.join("agents/claude/bin")), "no runtime reopened without valid isolation");
        assert!(!policy.reads(&f.dirs.workspace.join("file")));
        assert!(policy.env.drops(std::ffi::OsStr::new("HOME")), "path variables drop when isolation is invalid");
        assert!(policy.env.drops(std::ffi::OsStr::new("ANTHROPIC_API_KEY")));
    }

    #[test]
    fn a_delegation_accepts_only_exact_per_run_paths() {
        let f = delegation_fixture("paths");
        assert!(delegation_dirs_under(&f.data, &f.dirs.workspace, &f.env).is_some());
        let replace = |key: &str, value: &str| {
            let mut env = f.env.clone();
            for (name, current) in &mut env {
                if name == key {
                    *current = value.to_owned();
                }
            }
            env
        };
        // Another request's workspace, state or cache is not this request's.
        let other = f.data.join("delegation/req-2");
        assert!(delegation_dirs_under(&f.data, &other.join("workspace"), &f.env).is_none());
        assert!(
            delegation_dirs_under(
                &f.data,
                &f.dirs.workspace,
                &replace("CLAUDE_CONFIG_DIR", &other.join("state").to_string_lossy())
            )
            .is_none()
        );
        assert!(
            delegation_dirs_under(
                &f.data,
                &f.dirs.workspace,
                &replace("npm_config_cache", &f.dirs.state.join("other-cache").to_string_lossy())
            )
            .is_none()
        );
        assert!(
            delegation_dirs_under(
                &f.data,
                &f.dirs.workspace,
                &replace("XDG_CONFIG_HOME", &f.home.join(".config").to_string_lossy())
            )
            .is_none()
        );
        assert!(delegation_dirs_under(&f.data, &f.data.join("delegation/missing/workspace"), &f.env).is_none());
        #[cfg(unix)]
        {
            let link = f.data.parent().unwrap().join("workspace-link");
            std::os::unix::fs::symlink(&f.original, &link).unwrap();
            assert!(delegation_dirs_under(&f.data, &link, &f.env).is_none(), "a link out of the run folder");
        }
    }

    #[test]
    fn other_profiles_keep_their_own_environment_and_folders() {
        let f = delegation_fixture("plan");
        let policy = build_under(&f.data, &f.home, Profile::PlanReadOnly, &f.cfg, &f.env, None);
        assert!(policy.writable.contains(&f.dirs.state), "the agent's configured state stays writable");
        assert!(policy.readable.contains(&f.data.join("shared-memory")));
        assert!(!policy.hidden.contains(&f.home), "a plan thread still reads the user's home");
        assert!(!policy.env.drops(std::ffi::OsStr::new("ANTHROPIC_API_KEY")));
        assert!(!policy.env.drops(std::ffi::OsStr::new("CLAUDE_CODE_OAUTH_TOKEN")));
        assert!(policy.env.drops(std::ffi::OsStr::new("RANDOM_TOKEN")));
    }
}
