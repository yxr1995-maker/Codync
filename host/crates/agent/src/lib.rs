//! Coding agents on one computer, for an app that runs them: which are installed and how to install, start and
//! sign in to each ([`backends`], [`registry`], [`node`]), ACP over stdio ([`acp`]) with what they say as typed
//! [`events`] and the process tree each one starts ([`process`]), the proxy variables each starts with, their
//! permission modes ([`modes`]), the command each compacts its session with ([`compaction`]), where the skills they list keep their files ([`skill_files`]), which models to
//! try when one model's own limit is used up ([`models_chain`]), and more than one login per agent ([`accounts`]). With the `usage` feature, `usage`
//! reads each agent's plan limits.
//!
//! The app calls [`init`] once at start, before any agent runs.

pub mod accounts;
pub mod acp;
pub mod backends;
pub mod codex_app;
pub mod compaction;
pub mod config;
pub mod events;
pub mod footprint;
pub mod mcp_names;
pub mod models_chain;
pub mod modes;
pub mod native;
pub mod node;
#[cfg(feature = "usage")]
pub mod opencode;
pub mod own_memory;
pub mod pi;
pub mod process;
pub mod project_config;
pub mod project_mcp;
pub mod proxy;
pub mod readonly;
pub mod registry;
mod setup;
pub mod shell;
pub mod shim;
pub mod skill_files;
pub mod turbo;
#[cfg(feature = "usage")]
pub mod usage;

#[cfg(unix)]
mod process_unix;
#[cfg(windows)]
mod process_windows;

pub use setup::{Setup, init};

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Locks a std mutex even after a panic poisoned it: what it guards stays usable.
trait LockExt<T> {
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T> LockExt<T> for Mutex<T> {
    #[expect(clippy::disallowed_methods, reason = "the one place that locks a std mutex directly")]
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
pub(crate) use test_tempdir::TempDir;

#[cfg(test)]
mod test_tempdir {
    use std::ops::Deref;
    use std::path::{Component, Path, PathBuf};

    const MAX_ATTEMPTS: usize = 64;

    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(prefix: &str) -> Self {
            Self(create_unique_in(&std::env::temp_dir(), prefix, || uuid::Uuid::new_v4().simple().to_string()))
        }
    }

    impl Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // Cleanup must not hide the test result when the directory is already gone.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn validate_prefix(prefix: &str) {
        assert!(
            !prefix.is_empty() && !prefix.contains(['/', '\\', '\0']),
            "invalid temp dir prefix {prefix:?}: must be a single path component",
        );
        let mut components = Path::new(prefix).components();
        assert!(
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
            "invalid temp dir prefix {prefix:?}: must be a single normal path component",
        );
    }

    fn create_unique_in(base: &Path, prefix: &str, mut next_suffix: impl FnMut() -> String) -> PathBuf {
        validate_prefix(prefix);
        for _ in 0..MAX_ATTEMPTS {
            let suffix = next_suffix();
            assert!(!suffix.is_empty() && !suffix.contains(['/', '\\', '\0']), "invalid temp dir suffix {suffix:?}");
            let path = base.join(format!("{prefix}-{suffix}"));
            match std::fs::create_dir(&path) {
                Ok(()) => return path,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => panic!("create temp dir {}: {err}", path.display()),
            }
        }
        panic!("failed to allocate unique temp dir under {} after {MAX_ATTEMPTS} attempts", base.display());
    }

    #[test]
    fn temp_dir_is_removed_when_test_panics() {
        let mut created = PathBuf::new();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let dir = TempDir::new("codync-raii-panic");
            std::fs::write(dir.join("marker.txt"), "data").expect("write marker");
            created = dir.to_path_buf();
            assert!(created.is_dir());
            panic!("simulated test failure");
        }));
        assert!(outcome.is_err());
        assert!(!created.exists(), "RAII TempDir should be removed on panic: {}", created.display());
    }

    #[test]
    fn invalid_prefixes_are_rejected() {
        for bad in ["", ".", "..", "../escape", "/tmp/abs", "a/b", r"a\b", "bad\0name"] {
            let outcome = std::panic::catch_unwind(|| TempDir::new(bad));
            assert!(outcome.is_err(), "expected prefix {bad:?} to be rejected");
        }
    }

    #[test]
    fn existing_directory_collision_is_skipped_and_preserved_on_drop() {
        let base = TempDir::new("codync-collision-base");
        let existing = base.join("sample-dup");
        std::fs::create_dir(&existing).expect("create pre-existing dir");
        let sentinel = existing.join("keep.txt");
        std::fs::write(&sentinel, "intact").expect("write sentinel");

        let mut suffixes = ["dup", "dup", "fresh"].into_iter();
        let created = TempDir(create_unique_in(&base, "sample", || suffixes.next().expect("unused suffix").to_owned()));
        assert_eq!(created.as_ref(), base.join("sample-fresh").as_path());
        assert!(created.is_dir());
        drop(created);

        assert!(!base.join("sample-fresh").exists());
        assert!(existing.is_dir(), "pre-existing dir must remain intact");
        assert_eq!(std::fs::read_to_string(&sentinel).expect("read sentinel"), "intact");

        let exhausted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            create_unique_in(&base, "sample", || "dup".to_owned())
        }));
        assert!(exhausted.is_err(), "exhausting retries must panic instead of adopting existing dir");
        assert_eq!(std::fs::read_to_string(&sentinel).expect("sentinel still intact"), "intact");
    }
}
