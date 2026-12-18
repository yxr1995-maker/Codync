# Task Card: `fix/workflow-approvals-handoff` (`CF-WF-OPT-01-R1`)

- **日期**: 2026-12-18
- **分支 / Worktree**: `fix/workflow-approvals-handoff` (`/tmp/codync-wt-workflow-approvals-handoff`)
- **上游基线**: `origin/main` = `5648b220d3253f04452781857a44a83a41fa8fa1`（`5648b220d`）
- **上一阶段提交**: `291e6200c998b3ae5d858acc3ff80332e533c719`（`291e620`）

## Goal
1. 完成工作流聊天内审批与终态 handoff 卡片的视觉重构（对齐产品设计复核 notes 与 `docs/design/visual-language.md`、`PermissionCard.tsx`）。
2. 统一 Host 与 Desktop 之间的 Handoff `durationMs` / `startedAt` / `endedAt` 契约，并补充单元测试与 E2E 校验。
3. 补齐工作流聊天审批决策与打开运行相关的 PostHog 埋点（Host `observe` / `capture`、`reported` 校验目录、Desktop `track` 与事件文档）。
4. 同步仓库文档、补齐 `docs/dev-records/2026-12-18-workflow-approvals-handoff/` 四件套，并通过全量 Host、Desktop、Playwright 亮/暗双主题及 390px 窄宽验证。

## Constraints & Safety
- 版本保持 `2.64.0` 不变（`host/Cargo.toml` 与 `apps/desktop/package.json`）。
- 仅在隔离 Worktree 施工，**不合并 `main`、不 `git push`、不打包安装器、不替换系统应用、不修改本地正式数据库、不改动并发/限流或 DB schema**。
- `service.rs` 中运行期审批拒绝将卡片状态置为 `stopped` 的既有语义保持不变并在开发日志说明。
- 仓库提交内容与开发记录严禁出现本机个人目录或 Agent/Bot UUID；原始长日志与截图存放在隔离日志目录 `<isolated-logs>/cf-wf-opt-01-r1-20261218/`。

## Acceptance Criteria
1. `WorkflowApprovalCard` 待审态使用编号行 `decision-option.approval-answer` + `OptionBadge`（无实心 `<Button>`、`--added`、`workflow-card-link`），处理中展示行内 `Spinner` 并 `dimmed` 另一行；已决态折叠为单行 `request-line` 并支持 `Reveal` 展开；`Details` 与 `Open workflow` 均复用 `approval-card-details`。
2. `WorkflowHandoffCard` 去除绿色 `--added` chrome，仅在失败状态字/失败步骤名/错误正文使用 `danger`，将状态置于 meta 行首与运行号及耗时（`handoffDurationMs` -> `runClock`）同排，header 尾部放 `tr('Open workflow')` 动作。
3. `durationMs` 由 Host `finalize_run_handoff` 规范计算并下发，Desktop `handoffDurationMs` 支持 `durationMs` 优先及 `endedAt - startedAt` 回退。
4. PostHog 埋点完整覆盖 `workflow_step_decided`、`workflow_run_handoff`、`workflow_approval_answered`、`workflow_run_opened`，以及 `reported::Screen` 中的 `workflows` / `workflow` / `workflowRun` / `workflowEditor` / `workflowStep`，且无内容与隐私泄露。
5. Host `fmt` / `clippy` / 核心单测 / `workflows_e2e` / `work_e2e`、Desktop `typecheck` / `lint` / `npm test`、Playwright `e2e/workflow-chat-approval.spec.ts`（含亮/暗双主题及 390px 截图人工复核）、`repo-lint --staged` 与隐私扫描全数通过。
