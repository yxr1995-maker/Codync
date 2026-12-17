# Task Card: Restore Desktop Manual Concurrency Controls (2026-12-18)

- **Branch**: `feat/restore-manual-concurrency-dial`
- **Base Commit**: `5648b220d3253f04452781857a44a83a41fa8fa1` (`origin/main`, v2.64.0)
- **Worktree**: `<worktree>`

## Scope
1. Audit Host concurrency/dispatch mapping boundaries (`max_threads` & `max_concurrency`, `can_dispatch_work`, `try_acquire_locked`, `effective_group_limit`, `CODYNC_MAX_CONCURRENCY`, `CODYNC_MAX_GROUP_CONCURRENCY`), fix any boundary defect cleanly without re-enabling automatic pressure/backpressure throttling, and cover with unit tests.
2. Restore single-entry Desktop manual concurrency controls while keeping `SLOW` (`slowNearLimit`) disabled and avoiding duplicate entries:
   - Bot `Threads at once` (`maxThreads`) in `LimitsSection` (`apps/desktop/src/renderer/views/bots/Limits.tsx` + `.threads-input` in `bots.css`).
   - Group `Group concurrency limit` (`group_meta.maxConcurrency`) in `GroupMembersList` (`apps/desktop/src/renderer/views/chat/DetailsPanel.tsx`), expanding `GROUP_CONCURRENCY_LEVELS` in `group-concurrency.ts` to `[1, 2, 4, 6, 8, 12, 16]` with `Auto (up to 16)` default while retaining `ConcurrencyStatusValueRow` as a separate sibling row.
3. Update Desktop unit tests, align `apps/desktop/e2e/work.spec.ts`, add `apps/desktop/e2e/manual-concurrency-ui.spec.ts`, and verify Host, Desktop, E2E, `repo-lint`, and `bump-version.py check`.

## Constraints
- Single canonical UI entry per setting: omitted from `NewBotView.tsx`, `Workspace` card, and `GroupEditorView.tsx`.
- Keep `SLOW` / pressure / backpressure auto-throttling disabled; keep `2.64.0` unchanged.
- Do not modify `<main-checkout>`, `<ref-worktree>` (read-only reference only), `<codync-home>/codync.db`, port `19222`, or `<installed-app>`; do not merge `main` or push.
