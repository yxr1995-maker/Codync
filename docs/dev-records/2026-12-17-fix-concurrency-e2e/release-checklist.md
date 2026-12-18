# 发版与合入检查清单: `fix/concurrency-e2e`

- **日期**: 2026-12-17
- **源分支 / Worktree**: `fix/concurrency-e2e` (`/tmp/codync-wt-fix-concurrency-e2e`)
- **本地整合分支 / Worktree**: `integration/v2640-concurrency-e2e` (`/tmp/codync-wt-integration-v2640-concurrency-e2e`)
- **远端主线基线**: `origin/main` = `83e8706c47c55e76fe0688ce8f03c2390a9c2f23`（未推送；本地旧 `main` 仍停在 `d0d40c6058615e38925eb2a49464747695f05eb1` 且占用脏主 checkout，未触碰）
- **整合提交链（5 个提交线性基于 `origin/main`，无需 rebase/cherry-pick，原 hash 不变）**:
  1. `2759f3a30f27c227d0c81adaa529aebe0d5d15a2` — `fix(host): unblock foreground chat and own-folder concurrency`
  2. `ec6944ddd56e916657f588c4b687c5eb3c6a1d74` — `fix(desktop): remove user avatar from chat and thread bubbles`
  3. `972be3fe6b5e7653bb0933870cadc4cfecfba998` — `fix(concurrency,tests): prevent idle P3 starvation and align work_e2e`
  4. `7d8ffc8f39b4d2ce781cd7faaf583e56bae10471` — `fix(concurrency): disable automatic concurrency throttling`
  5. `9a93e33662962f3f51cbc2988eab2ce46d3d5b9e` — `docs(concurrency): add dev records and test evidence for e2e fix`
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

- [x] 未操作脏主 checkout `/Users/earan/Codync-builds/wave23-verify-20261203/repo`（本地旧 `main` 保持 `d0d40c605` 未动）
- [x] 未推送 GitHub（`origin/main` 保持 `83e8706c4`）、未修改 `~/.codync/codync.db`、未替换 `/Applications/Codync.app`
- [x] **独立验收官只读验收 PASS**：已复核通过并出具审计报告（基线 `9a93e33662962f3f51cbc2988eab2ce46d3d5b9e`）
- [x] **用户明确确认本地合并**：已获授权，在干净新 worktree `/tmp/codync-wt-integration-v2640-concurrency-e2e` 以 `--ff-only` 整合至本地分支 `integration/v2640-concurrency-e2e`（合入时工作树 clean）
- [ ] **可选发版后续（默认禁止，须另行明确授权）**：`git push` 至 GitHub `origin/main` 须单独授权；替换 `/Applications/Codync.app` 前需完整桌面构建与 `apps/desktop` 全套检查

## 4. 本地合并后快检记录（实跑于 `integration/v2640-concurrency-e2e` @ `9a93e33662962f3f51cbc2988eab2ce46d3d5b9e`）

- **环境**：`rustc 1.99.0 (b940084d7 2026-09-28)`、`CARGO_TARGET_DIR=/tmp/codync-target-fix-concurrency-e2e`、`node tools/temp-home.mjs`、`ulimit -n 4096`
- `(cd host && cargo fmt --all --check)`：`EXIT=0`
- `cargo clippy --locked --manifest-path host/Cargo.toml --test work_e2e --test ex15_bot_request_subtasks_e2e --test relay_context_e2e --test team_e2e -- -D warnings`：`EXIT=0`（0 warnings）
- `cargo clippy --locked --manifest-path host/Cargo.toml --bin codync-host`：`EXIT=0`（0 errors，40 项未改文件/未改行既有告警）
- `node --experimental-strip-types --test apps/desktop/src/renderer/views/user-avatar-entry.test.ts`：`EXIT=0`（3/3 passed, 83.68ms）
- Host 核心单元测试（10 个模块全部 `EXIT=0`，合计 **155/155**）：
  - `concurrency::tests`: 18/18 (0.07s, `EXIT=0`)
  - `chat::group::concurrency`: 9/9 (0.08s, `EXIT=0`)
  - `chat::group::tests`: 47/47 (8.68s, `EXIT=0`)
  - `chat::work::dispatch::tests`: 29/29 (5.39s, `EXIT=0`)
  - `agent::bot::queue::tests`: 14/14 (0.35s, `EXIT=0`)
  - `agent::bot::turn::tests`: 8/8 (0.55s, `EXIT=0`)
  - `agent::workspace::tests`: 3/3 (0.00s, `EXIT=0`)
  - `chat::work::plain::tests`: 2/2 (0.03s, `EXIT=0`)
  - `chat::work::worktree::tests`: 16/16 (6.15s, `EXIT=0`)
  - `api::group_meta`: 9/9 (0.26s, `EXIT=0`)
- `work_e2e` 全量：`EXIT=0`（**97 passed; 0 failed; 0 ignored**, 78.26s）
- **合并与快检后工作树状态**：`clean — nothing to commit`（本记录提交前）
