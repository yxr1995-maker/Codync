# Test Evidence (2026-12-18)

Log directory: `<log-dir>/`

## Host Verification
All commands run with `CARGO_TARGET_DIR=<cargo-target-dir>`, `ulimit -n 4096`, `unset CODYNC_HOME CODYNC_BOT CODYNC_AGENT_ACCOUNT`, wrapped with `node tools/temp-home.mjs`:
- `(cd host && cargo fmt --all --check)`: exit 0 (`host-fmt.log`)
- `cargo clippy --locked --manifest-path host/Cargo.toml --bin codync-host`: exit 0 (`host-clippy-bin.log`)
- `cargo clippy --locked --manifest-path host/Cargo.toml --bin codync-host --tests`: exit 0; 0 new warnings in `governor.rs`, `concurrency/tests.rs`, `dispatch.rs`, or added code in `group_meta.rs` (`host-clippy-tests.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host concurrency::tests`: exit 0 — **19 passed, 0 failed** (`host-test-concurrency.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host chat::group::concurrency`: exit 0 — **9 passed, 0 failed** (`host-test-group-concurrency.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host chat::group::tests`: exit 0 — **47 passed, 0 failed** (`host-test-group-tests.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host chat::work::dispatch::tests`: exit 0 — **30 passed, 0 failed** (`host-test-dispatch.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host api::group_meta`: exit 0 — **10 passed, 0 failed** (`host-test-api-group-meta.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host api::bots`: exit 0 — **10 passed, 0 failed** (`host-test-api-bots.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --bin codync-host api::host`: exit 0 — **2 passed, 0 failed** (`host-test-api-host.log`)
- `cargo test --locked --manifest-path host/Cargo.toml --test work_e2e`: exit 0 — **97 passed, 0 failed** (`host-test-work-e2e.log`)

## Desktop Checks & Isolated Playwright E2E
Sandbox isolated via `npm run dev -- --cdp` in `<dev-sandbox>` (`port: 19305`, `cdp: 29305`, never touching `19222` or `<codync-home>`), using `CODYNC_HOST_BIN=<cargo-target-dir>/debug/codync-host`, cleaned up immediately after tests:
- `npx playwright test -c e2e/playwright.config.ts e2e/manual-concurrency-ui.spec.ts`: exit 0 — **3 passed** (`e2e-manual-concurrency-ui.log`)
- `npx playwright test -c e2e/playwright.config.ts e2e/details-panel-dock.spec.ts`: exit 0 — **1 passed** (`e2e-details-panel-dock.log`)
- `npx playwright test -c e2e/playwright.config.ts e2e/work.spec.ts -g "Settings holds"` (with `appLanguage: "en"` in sandbox): exit 0 — **1 passed** (`e2e-work-threads-at-once.log`)
- Visual screenshots inspected via `read_file`:
  - `<log-dir>/screenshots/bot-threads-at-once.png`: `Limits` card displays `Threads at once` (`Unlimited` / `Specific number`) + `At most: 16` tabular-nums input, `Near usage limit` omits `Slow down near usage limit`.
  - `<log-dir>/screenshots/group-concurrency-limit.png`: `Members` card displays `Who answers`, `Group concurrency limit` (`16`), and `Auto concurrency` (`0 / 16`, `Pressure: Elevated`) as separate hairline-divided rows.
- Post-final-edit Desktop & Compliance verification (run after final E2E and doc edits):
  - `npm --prefix apps/desktop run typecheck`: exit 0 (`desktop-typecheck.log`)
  - `npm --prefix apps/desktop run lint`: exit 0 (`desktop-lint.log`)
  - `npm --prefix apps/desktop test`: exit 0 — **1480 passed, 0 failed** (`desktop-test.log`)
  - `npm --prefix apps/desktop run build`: exit 0 (`desktop-build.log`)
  - `python3 tools/bump-version.py check`: exit 0 (`2.64.0`, `bump-version-check.log`)
  - `node tools/repo-lint.mjs`: 0 violations on modified/new files; full-repo run exits 1 only on pre-existing baseline issues across 4 rule categories distributed over 8 untouched files (`tracing-error-format` in 4 files, `prompt-format` in 2 files, `suppress-reason` in 1 file, `fixed-sleep` in 1 file; `repo-lint.log`)
  - `node tools/repo-lint.mjs --staged` & `.githooks`: verified on commit (`pre-commit` + `commit-msg`).
