# Dev Log: Restore Desktop Manual Concurrency Controls (2026-12-18)

## 1. Host Boundary & `can_dispatch_work` Investigation

Inspected `host/src/concurrency/governor.rs`, `host/src/chat/work/dispatch.rs`, `host/src/chat/group.rs`, `host/src/chat/group/concurrency.rs`, `host/src/api/group_meta.rs`, `host/src/api/bots.rs`, and `host/src/api/host.rs`:

1. **Bot `max_threads: None` (`Unlimited`)**:
   - `dispatch::seats_left` returns `usize::MAX`, so per-bot task dispatch is uncapped at the bot tier and bounded only by the host-wide governor budget (`MAX_CONCURRENCY = 16`, or `CODYNC_MAX_CONCURRENCY` when set).
   - `try_acquire_locked` enforces `active_total < budget`, while `P0Foreground` retains its 1-slot floor (`active_p0 == 0`).
2. **Bot `max_threads: Some(n)` and `can_dispatch_work_at` Defect**:
   - `dispatch::seats_left` limits active tasks for that bot to `n` (clamped at runtime by `try_acquire_locked` against `budget` and `SharedFolder` lease).
   - **Boundary defect found at `host/src/concurrency/governor.rs:453-458`**: previously `can_dispatch_work_at` checked `if configured_limit.is_none() || state.env_override.is_some() { state.active_total.saturating_add(extra_planned) < budget } else { true }`. Whenever a bot configured `max_threads: Some(n)` (for example `n = 20` or `MAX_THREADS = 99`, or `n = 4` while global `active_total == 16`) without `CODYNC_MAX_CONCURRENCY`, the `else { true }` branch bypassed `budget = 16`, allowing `dispatch::plan` to transition extra tasks from `Status::Waiting` into `Status::Working` and block inside `Actor::acquire_turn_permit` (`Queued`) instead of holding them in `Status::Waiting` (`deferred_by_governor` + `note_waiting_bot_if_epoch`).
   - **Fix**: removed the `else { true }` bypass in `host/src/concurrency/governor.rs` (`can_dispatch_work` / `can_dispatch_work_at`) so all non-`P0Foreground` work checks `state.active_total.saturating_add(extra_planned) < budget`, while `P0Foreground` preserves its 1-slot floor and `SharedFolder` lease exclusion still applies first. `CODYNC_MAX_CONCURRENCY` overrides `budget` uniformly in both `can_dispatch_work_at` and `try_acquire_locked`.
   - Note: `dispatch::plan` computes `free` using `seats_left` and still enforces per-bot `n`, while `governor.can_dispatch_work` now cleanly gates global `budget` (`16` or env override) for `n > 16` (`20`, `99`) and saturated pools.
3. **Group `max_concurrency` (`None` / `1..=16` / Env Override)**:
   - `api/group_meta.rs` returns `hostMaxConcurrency = hub.concurrency.group_hardware_cap()` (`16`, or `min(CODYNC_MAX_CONCURRENCY, CODYNC_MAX_GROUP_CONCURRENCY)`) and `effectiveConcurrency = hub.concurrency.effective_group_limit(meta.max_concurrency)` (`16` for `None`, `n.min(cap)` for `Some(n)`).
   - `chat::group::effective_limit` delegates directly to `hub.concurrency.effective_group_limit(max_concurrency)` without automatic CPU/RAM/pressure throttling (`group_hardware_cap = 16`), and `dispatch_member_pooled` acquires `GovernorPermit` under the global pool.
   - `api/bots.rs` and `shared/work.ts` already expose `unlimitedThreads: true`, `maxThreadsLimit: 99`, `SEEDED_THREADS: 3`, and `MAX_THREADS: 99`; `Languages/*.json` already contain all required translation keys.

## 2. Changes Applied

### Host
- `host/src/concurrency/governor.rs`: removed `else { true }` bypass in `can_dispatch_work_at` so positive `max_threads` respects `budget` (`16` or `CODYNC_MAX_CONCURRENCY`); kept `P0Foreground` floor intact.
- `host/src/concurrency/tests.rs`: added `can_dispatch_work_enforces_global_budget_for_positive_max_threads` covering `None`, `Some(4)`, `Some(20)`, `Some(99)`, saturated 16-slot pool, `P0Foreground` floor, and `CODYNC_MAX_CONCURRENCY=3`.
- `host/src/chat/work/dispatch.rs`: added `high_max_threads_caps_plan_at_global_16_budget_and_defers_remaining` (`maxThreads: Some(20)` plans 16, leaves 4 `Status::Waiting`, and registers waiting bot for wake).
- `host/src/api/group_meta.rs`: added `group_meta_get_reports_auto_16_and_honors_manual_and_env_caps` (`maxConcurrency` `None -> 16`, `4 -> 4`, `16 -> 16`, `CODYNC_MAX_GROUP_CONCURRENCY=3` caps `hostMaxConcurrency`/`effectiveConcurrency`/`effective_limit` without rewriting `2 <= 3`).

### Desktop UI & Tests
- `apps/desktop/src/renderer/views/bots/Limits.tsx`: restored `ThreadsAtOnce` from `e1fc35901` (`SegmentedChoice` `Unlimited` / `Specific number` + `Reveal` `.field-box.threads-input` numeric input `1..=maxThreadsLimit`), leaving `SLOW` (`slowNearLimit`) disabled.
- `apps/desktop/src/renderer/views/bots/bots.css`: restored `.threads-input` (`width: 64px; text-align: right; font-variant-numeric: tabular-nums;`), preserving `visual-language.md` 4px grid and fill-no-border rules.
- `apps/desktop/src/renderer/views/chat/group-concurrency.ts`: expanded `GROUP_CONCURRENCY_LEVELS` to `[1, 2, 4, 6, 8, 12, 16]` and `ConcurrencyChoice` union.
- `apps/desktop/src/renderer/views/chat/DetailsPanel.tsx`: restored `<ValueRow label="Group concurrency limit" detail={overCap ? 'Limited by this computer' : null}>` with `<ChoicePicker>` directly beneath `<ValueRow label="Who answers">` in `GroupMembersList`, keeping `<ConcurrencyStatusValueRow>` as a separate direct sibling row and leaving `GroupEditorView.tsx` untouched.
- Updated unit tests (`workspace-card-section.test.ts`, `group-concurrency.test.ts`, `batch3-b2-ui.test.ts`) to assert restored single-entry manual controls (`16` cap, `Unlimited`, `Auto (up to 16)`) while keeping `SLOW` and duplicates off.
- Aligned `apps/desktop/e2e/work.spec.ts` (`Plugins` heading order & dropped obsolete `Slow down near usage limit` assertions) and added `apps/desktop/e2e/manual-concurrency-ui.spec.ts` (New bot sheet exclusion, `Threads at once` persistence + queueing release, `Group concurrency limit` `4`/`16`/`Auto (up to 16)` persistence + `GroupEditorView` exclusion).
