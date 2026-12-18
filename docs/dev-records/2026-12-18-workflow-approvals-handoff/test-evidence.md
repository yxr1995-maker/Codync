# 测试证据汇总: `fix/workflow-approvals-handoff` (`CF-WF-OPT-01-R1`)

- **验证基线**: 基于 `291e6200c998b3ae5d858acc3ff80332e533c719` 完成 `CF-WF-OPT-01-R1` UI 与非 UI 返工后的最终冻结代码；提交后已在最终 `HEAD` 复测确认代码与工作区 clean。
- **测试隔离环境**:
  - Rust: `rustc 1.97.1 (8bab26f4f 2026-07-14)` / `cargo 1.97.1 (c980f4866 2026-06-30)`、`CARGO_TARGET_DIR=/tmp/codync-target-workflow-approvals-handoff`、`ulimit -n 4096`、`node tools/temp-home.mjs`
  - Desktop Sandbox: 隔离 Worktree 沙盒（`~/.codync-dev-codync-wt-workflow-approvals-handoff`，独立端口 `19305` 与 CDP `29305`，`CODYNC_HOST_BIN` 指向新建二进制，不触碰 `/Applications/Codync.app` 或正式 `~/.codync/codync.db`）
- **原始日志与截图目录（脱敏隔离路径，不随仓库提交）**: `<isolated-logs>/cf-wf-opt-01-r1-20261218/`

---

## 1. Host 检查（`host/`）

| 检查命令 | 退出码 | 结果计数 / 详情 | 日志 |
|---|---:|---|---|
| `(cd host && cargo fmt --all --check)` | `0` | 无格式差异 | `host-batch1.log` |
| `cargo clippy --locked --manifest-path host/Cargo.toml --test workflows_e2e -- -D warnings` | `0` | 0 warnings | `host-batch1.log` |
| `cargo clippy --locked --manifest-path host/Cargo.toml --test work_e2e -- -D warnings` | `0` | 0 warnings | `host-batch2-e2e.log` |
| `cargo clippy --locked --manifest-path host/Cargo.toml --bin codync-host` | `0` | 0 errors；仅未改动基线文件存在 44 项既有告警（`workflows/`、`analytics/` 新增与改动代码 0 告警） | `host-batch1.log` |
| `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --bin codync-host -- workflows:: store::entries::tests:: prompt:: tui::view::workflows::tests:: agent::bot:: analytics::` | `0` | **276 passed; 0 failed; 0 ignored** (2291 filtered out, 12.21s) | `host-batch1.log` |
| `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --test workflows_e2e` | `0` | **7 passed; 0 failed; 0 ignored** (5.97s) | `host-batch2-e2e.log` |
| `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --test work_e2e` | `0` | **97 passed; 0 failed; 0 ignored** (66.35s) | `host-batch2-e2e.log` |

---

## 2. Desktop 静态检查、UI 规则校验与单元测试（`apps/desktop/`）

| 检查命令 | 退出码 | 结果计数 / 详情 | 日志 |
|---|---:|---|---|
| `grep -n "added\|workflow-card-link\|<Button" apps/desktop/src/renderer/views/chat/WorkflowApprovalCard.tsx apps/desktop/src/renderer/views/chat/WorkflowHandoffCard.tsx` | `1` | **0 命中**；且两文件 `gap` 仅使用 `2` / `4` / `8` / `12`（已决 `request-detail` 沿用既有 `6`） | `desktop-checks.log` |
| `(cd apps/desktop && npm run typecheck)` | `0` | TypeScript 0 错误 | `desktop-checks.log` |
| `(cd apps/desktop && npm run lint)` | `0` | ESLint: No issues found | `desktop-checks.log` |
| `(cd apps/desktop && npm test)` | `0` | **1486 passed; 0 failed; 0 cancelled; 0 skipped** (34.43s；含 `analytics.test.ts`、`workflow.test.ts`、`bot-store-workflow.test.ts`) | `desktop-checks.log` |

---

## 3. Playwright 真实沙盒端到端与视觉截图（`e2e/workflow-chat-approval.spec.ts`）

- **运行命令**: `(cd apps/desktop && WORKFLOW_CHAT_SHOTS=<isolated-logs>/cf-wf-opt-01-r1-20261218 npx playwright test e2e/workflow-chat-approval.spec.ts)`
- **结果**: `EXIT=0`，**2 passed**（6.0s），日志见 `playwright-workflow-chat-approval.log`。
- **覆盖场景**:
  1. **待审审批卡**：编号行 `decision-option.approval-answer`（`1 Approve` / `2 Reject`）、hover `--field` 填充、长文案 `Details` toggle（`aria-expanded`）、`Open workflow` 头部链接、点击时 `MutationObserver` 同步验证 `spinner` +  sibling `.dimmed` + `disabled`。
  2. **已决审批行**：折叠为单行 `request-line`（统一灰色图标与 `Approved` 文字，0 绿色 `--added` chrome），点击 `<Reveal>` 展开显示完整问题与 `Open workflow`。
  3. **Done Handoff 卡**：显示 `Done` · `Run 1` · 真实计算耗时（`3s`）、头部 `Open workflow`、0 `--added` 绿色元素。
  4. **Reject 与 Failed Handoff**：Reject 运行内审批卡后卡片折叠为 `Stopped`；失败运行 `workflow-handoff-failed` 头部图标保持 `--secondary`，仅 `Failed`、失败步骤名与错误正文使用 `--danger`。
  5. **390px 窄宽截断**：在 `390x800` 视口下验证 header 标题单行省略截断且不折行（`truncated: true, titleSingleLine: true, openSingleLine: true, sameRow: true`）。
- **双主题截图实看复核（共 10 张 PNG，亮/暗各 5 组，均已逐张读图确认）**：
  - `workflow-approval-pending-{light,dark}.png`
  - `workflow-approval-settled-{light,dark}.png`
  - `workflow-handoff-done-{light,dark}.png`
  - `workflow-handoff-narrow-390-{light,dark}.png`
  - `workflow-handoff-failed-{light,dark}.png`

---

## 4. 仓库规范、版本与脱敏扫描

- `node tools/repo-lint.mjs --staged`: `EXIT=0`
- 个人主目录路径与内部 Bot/Agent UUID 扫描（`git diff 5648b220d..HEAD` 新增行）: **0 命中**
- 版本核对：`host/Cargo.toml` = `2.64.0`、`apps/desktop/package.json` = `2.64.0`
- 最终 `HEAD` 状态：`git status` clean，未执行任何合入、推送或系统安装包替换操作。
