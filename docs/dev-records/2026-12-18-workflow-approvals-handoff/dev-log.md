# 隔离开发日志: `fix/workflow-approvals-handoff` (`CF-WF-OPT-01-R1`)

- **Worktree**: `/tmp/codync-wt-workflow-approvals-handoff`
- **Target Dir**: `/tmp/codync-target-workflow-approvals-handoff`
- **记录原则**: 仅保留改动定位、设计语义决策与脱敏日志索引；原始大日志与截图保存在隔离日志目录 `<isolated-logs>/cf-wf-opt-01-r1-20261218/`。

---

## 1. 基线 commit `291e620`（53 文件）改动分布与必要性说明

相对 `origin/main`（`5648b220d`），基线提交 `291e620` 的 53 个文件均为工作流聊天审批、双向状态同步与终态 handoff 的必需改动，按子系统构成如下：

1. **Host 工作流引擎、Actor、Store、API、Prompt、Push 与 TUI（20 文件）**：
   - `host/src/workflows/{mod,graph,run,script,script_parse,script_run,service,tools,agent}.rs`：`RunContext` 发起者追踪、审批卡片持久化（`workflow-approval-*`）、`service.rs` 双向审批决策与重入对齐、`finalize_run_handoff` 终态通知投递与异步唤醒、脚本步骤标签/安全上限完善。
   - `host/src/agent/bot/{cmd,queue,turn}.rs`、`host/src/hub.rs`、`host/src/api/workflows.rs`、`host/src/chat/team/control/runs.rs`、`host/src/prompt/{note,tag}.rs`、`host/src/remote/push.rs`、`host/src/store/entries.rs`、`host/src/tui/view/workflows.rs`：工作流 `WorkflowHandoff` 唤醒指令与安全 XML 标签格式、等待计数与推送通知路由、TUI 工作流状态视图对齐。
2. **Host 集成测试（1 文件）**：
   - `host/tests/workflows_e2e.rs`：覆盖图工作流与脚本工作流的聊天审批、双向清理及终态 handoff 回归测试。
3. **Desktop 共享模型、Store、通知、画布、聊天卡片与测试（22 文件）**：
   - `apps/desktop/src/shared/{alerts,ipc,models}.ts`、`apps/desktop/src/main/notifications.ts`：通知深链 `runId` 与内联卡片载荷定义。
   - `apps/desktop/src/renderer/lib/notification-dot.ts`、`apps/desktop/src/renderer/store/bot-store.ts`、`apps/desktop/src/renderer/views/{ChatWindow,NavRail}.tsx`：`workflowsDot` 双向状态、聊天内点击审批（`decideWorkflowApproval`）与跳转工作流（`OpenWorkflow`）。
   - `apps/desktop/src/renderer/views/chat/{ChatRows,WorkflowApprovalCard,WorkflowHandoffCard}.tsx` 与 `permission-card.css`、以及 `workflows/{WorkflowHud,WorkflowNodes,WorkflowsView,validate,workflow}.ts`：工作流聊天卡片渲染与画布/HUD 同步。
   - 配套单测与 E2E：`alerts.test.ts`、`notification-dot.test.ts`、`chat-items.test.ts`、`workflow.test.ts`、`e2e/workflow-chat-approval.spec.ts`。
4. **本地化字典（10 文件）**：
   - `apps/ios/Kit/Sources/CodyncKit/Resources/Languages/{de,es,fr,it,ja,ko,pt-BR,ru,zh-Hans,zh-Hant}.json`：桌面与手机共享词条表（各 +5/-? 行，补充 `"Open workflow"` 与 handoff/approval 状态译文）。

---

## 2. 本轮 `CF-WF-OPT-01-R1` 非 UI 返工决策

### 2.1 `durationMs` / `startedAt` / `endedAt` 契约统一
- **问题**：此前 `host/src/workflows/run.rs` 在 `finalize_run_handoff` 仅下发 `startedAt` / `endedAt` 却未下发 `durationMs`，而 `WorkflowHandoffCard.tsx` 仅读取 `handoff.durationMs`，导致耗时从未在卡片渲染。
- **修复**：
  - Host `host/src/workflows/run.rs` 新增 `handoff_duration_ms(started_at, ended_at)`，当两端时间戳均有效（`> 0`）时计算并随 `workflowHandoff` 一并下发 `durationMs`（同时保留 `startedAt` 和 `endedAt`），覆盖图工作流与脚本工作流共用路径。
  - Desktop `apps/desktop/src/shared/models.ts` 为 `WorkflowHandoffPayload` 补充 `summary?`、`startedAt?`、`endedAt?` 字段；`apps/desktop/src/renderer/views/workflows/workflow.ts` 新增纯函数 `handoffDurationMs`，优先采用合法非负 `durationMs`，缺失时按 `Math.max(0, endedAt - startedAt)` 回退解析。
  - 在 `run.rs` 单测、`host/tests/workflows_e2e.rs` 及 `workflow.test.ts` 中补充对齐断言。

### 2.2 `service.rs` 拒绝审批状态 `stopped` 语义保留说明
- `host/src/workflows/service.rs:364-370` 中：当审批步骤属于某个运行（`run_id.is_some()`）且用户点击 `Reject`（`approved == false`）时，Host 会将该步骤卡片状态写为 `"stopped"`（随后停止整次运行）；仅当独立测试某一步骤（`run_id.is_none()`）拒绝时才写为 `"rejected"`。
- 该行为符合 `docs/design/workflows.md`“Rejecting stops the run”的产品语义，避免运行停止后卡片仍误导为可单独继续的状态，因此本轮保持原有状态机不变，并在 `docs/design/workflows.md` 补充显式说明；`service.rs` 仅针对已删除步骤补充 `Refused::error("not_found", ...)` 以便错误分类可观测。

### 2.3 PostHog 规范埋点补齐
- 遵循 `AGENTS.md` 隐私与事件目录原则（不传题目、步骤标题、脚本内容或错误正文，所有桌面 `track` 事件在 `reported.rs` 白名单强制校验）：
  - **Host 边界（`event.rs`、`observe.rs`）**：观测 `decideWorkflowStep` 发出 `workflow_step_decided`（记录 `approved`、`outcome: decided|failed` 及安全错误分类 `not_found|other`）；`finalize_run_handoff` 发出 `workflow_run_handoff`（记录 `status`、`posted`、`woke`、`has_duration`）。
  - **Desktop 客户端（`shared/analytics.ts`、`bot-store.ts`、`NavRail.tsx`、`ChatWindow.tsx`、`WorkflowsView.tsx`）**：增加 `workflow_approval_answered`（chat 卡片点击后成功/失败分类 `not_found|refused|network|other`）和 `workflow_run_opened`（`from`: `approval_card` / `handoff_card` / `notification` / `history`）。
  - **屏幕白名单补齐（`reported.rs::Screen`）**：补全既有 `workflows`、`workflow`、`workflowRun`、`workflowEditor`、`workflowStep` 变体，避免桌面端页面曝光被折叠为 `other`。

---

## 3. 本轮 UI 设计对齐返工（已收到并完整落实产品设计官复核 notes）

按产品设计官复核 notes 与 `docs/design/visual-language.md`、`PermissionCard.tsx` 实现要求，同步完成 UI 重构：
1. **`WorkflowApprovalCard.tsx`（待审态）**：
   - 改用 `<VStack gap={2} className="decision-options">` 内双 `button.decision-option.approval-answer` + `OptionBadge`（`1 Approve` / `2 Reject`），彻底移除实心 `<Button>`；点击处理中对应行展示 `<Spinner size={12} />`、另一行加 `dimmed` 且双行 `disabled`。
   - 外层 `gap={12}`，内部 `VStack gap={8}` + `VStack gap={4}`；header 标题使用 `truncate grow` 并移除 `<Spacer />`；header 尾与长文案 `Details` 展开动作均采用 `button.approval-card-details` + `disclosure-chevron`（长文案才显示 `Details`，不设额外文字替换）。
2. **`WorkflowApprovalCard.tsx`（已决态）**：
   - 折叠为与 `PermissionCard` 同构的 `button.request-line` 单行（统一 `var(--secondary)` 灰色图标与 `Approved` / `Rejected` / `Stopped` 文字表达，移除 `--added` 与彩色标记），点击通过 `<Reveal>` 展开 `.request-detail`（`gap={6}`，内含 selectable 问题、context 与 `Open workflow`）。
3. **`WorkflowHandoffCard.tsx`（终态通知，本轮不做折叠）**：
   - 移除绿色 `--added` chrome，图标统一 `var(--secondary)`；`failed` 仅在状态字、`failedStepTitle` 与错误正文保留 `danger`。
   - 将状态移至 meta 行开头（与 `Run {number}`、基于 `handoffDurationMs` + `runClock` 计算的耗时、`failedStepTitle` 同列）；将 `tr('Open workflow')` 移入 header 尾部 `approval-card-details`，删除底部独立按钮行。
4. **CSS 清理（`permission-card.css`）**：
   - 删除 `.workflow-card-link`、`.workflow-card-link:hover` 与 `.workflow-approval-actions`，未新增任何像素 token 或样式原语。

---

## 4. 文档同步记录
- 更新 `docs/features/workflows.md`、`docs/design/workflows.md`、`docs/design/notification-dots.md`、`docs/reference/analytics-events.md` 及 `web/content/docs/workflows.mdx`。
