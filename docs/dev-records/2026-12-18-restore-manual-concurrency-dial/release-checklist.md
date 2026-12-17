# Release Checklist (2026-12-18)

- **Baseline SHA**: `5648b220d3253f04452781857a44a83a41fa8fa1` (`origin/main`, v2.64.0)
- **Target Branch**: `feat/restore-manual-concurrency-dial`
- **Version Status**: `python3 tools/bump-version.py check` -> `2.64.0` (unchanged)
- **Rollback Point**: `git reset --hard 5648b220d3253f04452781857a44a83a41fa8fa1` (or revert the branch commit)

## Pre-handoff Safety Checks
- [x] Main checkout `<main-checkout>` (`pr-d-cross-machine-group`) untouched.
- [x] Prior reference draft `<ref-worktree>` untouched.
- [x] Production `<codync-home>/codync.db`, port `19222`, and `<installed-app>` untouched.
- [x] Not merged into `main` and not pushed to remote (`git push` not run).
- [x] Dev sandbox `<dev-sandbox>` torn down after E2E verification.
