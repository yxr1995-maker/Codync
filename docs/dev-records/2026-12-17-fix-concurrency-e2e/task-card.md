# Task Card: 修复并发 E2E 失败并关闭自动并发限制

- **日期**: 2026-12-17
- **分支 / Worktree**: `fix/concurrency-e2e` (`/tmp/codync-wt-fix-concurrency-e2e`)
- **基线与保留祖先**:
  - 上游官方 v2.64.0: `e1fc35901bcb82648acf24c4a70f77e4cfee0a63`
  - Fork merge v2.64.0: `83e8706c47c55e76fe0688ce8f03c2390a9c2f23`
  - 并发修复 (`own_folder` / 前台不锁): `2759f3a30f27c227d0c81adaa529aebe0d5d15a2`
  - 去气泡头像修复: `ec6944ddd56e916657f588c4b687c5eb3c6a1d74`

## Goal
1. 诊断并最小修复并发改动后 `work_e2e` 中的 4 个失败项（区分产品逻辑 bug、上游基线断言冲突、环境负载超时）。
2. 按用户明确指令**关闭自动并发上限 / 自动并发池限流**（取消 CPU/RAM `hardware_cap`、系统负载 `target_for_pressure`、上游回压 `target_for_backpressure`、`tier_cap` 降载、`group.rs` `runtime_pressure_cap == 1` 强制串行），保留默认直接开 **16 并发**，同时保留 `2759f3a30` 隔离锁边界与其余全部 Fork 功能（头像修复、文书工作台、EX-15、W8-09、Profile 同步等）。

## Constraints & Safety
- 隔离 worktree 施工，严禁操作 `/Users/earan/Codync-builds/wave23-verify-20261203/repo`（存在 5444 staged deletions）。
- 验证与审计通过后准备就绪，**等待用户明确确认后才合并**；未经授权不得 merge 到 `main`、不得 `git push`、不得替换 `/Applications/Codync.app`、不得修改 `~/.codync/codync.db`。
- 仓库内仅落盘脱敏开发记录，测试原始大日志保留在隔离本地日志路径。

## Acceptance Criteria
1. `ec6944ddd`、`2759f3a30`、`83e8706c4` 均为当前分支祖先；`apps/desktop`、文书工作台、EX-15、W8-09 等非限流 Fork 特性无回归破坏。
2. 全局与群聊默认并发上限为 `MAX_CONCURRENCY = 16`，显式 `CODYNC_MAX_CONCURRENCY` / `CODYNC_MAX_GROUP_CONCURRENCY`、`max_threads` / `max_concurrency`、`SharedFolder` 串行及 `P0Foreground` 保底仍生效。
3. `cargo fmt --all --check`、`clippy`（改动目标）、并发/群聊/派单/worktree/team 单测、`work_e2e` 全量（97 项）、`ex15_bot_request_subtasks_e2e`、`relay_context_e2e`、`team_e2e` 实跑通过（任何波动或既有警告如实记录）。
4. 独立 Auditor (`67dc6dcd-4879-46df-8d69-804605dadcdf`) 只读审计通过后等待用户确认合并。
