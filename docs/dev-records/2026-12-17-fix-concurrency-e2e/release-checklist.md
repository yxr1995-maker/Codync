# 发版与合入检查清单: `fix/concurrency-e2e`

- **日期**: 2026-12-17
- **目标分支 / Worktree**: `fix/concurrency-e2e` (`/tmp/codync-wt-fix-concurrency-e2e`)
- **文档落仓范围**: `docs/dev-records/2026-12-17-fix-concurrency-e2e/`（仅含脱敏记录与本地日志索引，不含原始大日志）

---

## 1. 祖先链与特性保留核对

- [x] 上游官方 v2.64.0 祖先保留：`e1fc35901bcb82648acf24c4a70f77e4cfee0a63`
- [x] Fork 合并基线保留：`83e8706c47c55e76fe0688ce8f03c2390a9c2f23`
- [x] 前台/自有目录并发修复保留：`2759f3a30f27c227d0c81adaa529aebe0d5d15a2`
- [x] 去气泡头像修复保留：`ec6944ddd56e916657f588c4b687c5eb3c6a1d74`（后续并发改动 `ec6944ddd..7d8ffc8f3` 仅改 11 个 `host/` 文件，`apps/desktop/` 未被触碰）
- [x] 用户指令兑现：`7d8ffc8f3` 已关闭基于 CPU/RAM/负载/上游回压的自动并发降档（默认 `MAX_CONCURRENCY = 16`），保留显式 env/配置上限与 `SharedFolder` 目录串行保护

## 2. 质量与测试门禁核对

- [x] `host` 代码格式：`cargo fmt --all --check` 通过
- [x] E2E 目标 `clippy -D warnings`：`work_e2e`、`ex15_bot_request_subtasks_e2e`、`relay_context_e2e`、`team_e2e` 通过
- [x] 并发 / 群聊 / 派单 / worktree / queue / turn / plain / workspace / group_meta 10 个单元测试模块全通过（155/155）
- [x] 全量 E2E 通过：`work_e2e` (97/97)、`ex15_bot_request_subtasks_e2e` (5/5)、`relay_context_e2e` (4/4)、`team_e2e` (8/8)
- [x] Desktop 头像单测：`user-avatar-entry.test.ts` 通过（3/3，Node `--experimental-strip-types` 直接运行）
- [ ] **未在本 worktree 实跑项说明（如实披露，不伪称全过）**：
  - `apps/desktop` 完整 `tsc` / `eslint` / `npm test`：隔离 worktree 依 `.worktreeinclude` 不含 `node_modules`，未执行安装依赖或前端全量测试。
  - `host` 全仓库 `cargo clippy --all-targets -- -D warnings`：存在未改动文件的既有告警（70 项 baseline/既有提示），未越界修改无关模块。
  - `chat::team`（`--test-threads=1`）中的上游跨机 P2P `waiting_tests`：串行同进程连续跑时出现 2-3 项 `take_team_request` 5s 接收超时（`host/src/chat/team/remote.rs:3341`），3 项单跑 `--exact` 均在 0.19s-0.29s 通过，且 `remote.rs` 自 `83e8706c4` 后零改动；已在 `test-evidence.md` 如实列出。

## 3. 安全红线与审批门禁（合入前必核）

- [x] 未操作脏主 checkout `/Users/earan/Codync-builds/wave23-verify-20261203/repo`
- [x] 未推送 GitHub、未修改 `~/.codync/codync.db`、未替换 `/Applications/Codync.app`
- [ ] **独立 Auditor (`67dc6dcd-4879-46df-8d69-804605dadcdf`) 验收**：待总控派发只读复核并出具通过结论
- [ ] **用户睡醒后明确确认本地合并**：未获用户再次确认前，严禁合入目标分支
- [ ] **可选发版后续（默认禁止，须另行明确授权）**：替换 `/Applications/Codync.app` 前需完整桌面构建与 `apps/desktop` 全套检查；`git push` 须单独授权
