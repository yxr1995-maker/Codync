# 发版与合入检查清单: `fix/workflow-approvals-handoff` (`CF-WF-OPT-01-R1`)

- **日期**: 2026-12-18
- **源分支 / Worktree**: `fix/workflow-approvals-handoff` (`/tmp/codync-wt-workflow-approvals-handoff`)
- **远端主线基线**: `origin/main` = `5648b220d3253f04452781857a44a83a41fa8fa1`（未推送）

---

## 1. 版本号与安全红线确认

- [x] **版本号保持 `2.64.0` 不变**：核对 `host/Cargo.toml`（`version = "2.64.0"`）与 `apps/desktop/package.json`（`"version": "2.64.0"`）均未发生版本变更。
- [x] 未合并 `main`、未 `git push`、未打包桌面安装包、未替换 `/Applications/Codync.app`、未触碰个人生产数据库、未修改并发/限流或 DB schema。
- [x] 仓库 diff 与开发记录个人路径/UUID 扫描 **0 命中**。

---

## 2. 跨端影响核查（对应 `AGENTS.md` Cross-platform UI changes）

- **Desktop (`apps/desktop`)**：已同步完成内联聊天审批卡片（`WorkflowApprovalCard.tsx`）、终态 handoff 卡片（`WorkflowHandoffCard.tsx`）、`permission-card.css` 清理、`durationMs`/`handoffDurationMs` 契约统一、PostHog 埋点与 Playwright E2E 验证。
- **iOS (`apps/ios/`) & Android (`apps/android/`)**：
  - 状态：**不受影响（无需卡片 UI 同步）**。
  - 原因：核查 `apps/ios/Kit/Sources/CodyncUI/Chat/ChatRows.swift` 与 `apps/android/app/src/main/kotlin/com/codync/android/ChatRows.kt`，移动端聊天记录目前通过 `EntryKind::Notice` 的通用 `data.text` 回退渲染通知文本，尚未引入交互式内联 `workflowApproval` / `workflowHandoff` 聊天卡片；移动端的审批交互保留在 Workflows 标签页运行详情中，10 国语言字典（`apps/ios/Kit/Sources/CodyncKit/Resources/Languages/*.json`）已在基线提交共享补齐，Host API `decideWorkflowStep` 埋点（`workflow_step_decided`）已自动覆盖移动端调用。
- **Terminal UI (`host/src/tui/`)**：
  - 状态：**不受影响（聊天无需改版，管理视图已同步）**。
  - 原因：`host/src/tui/view/transcript.rs` 对 `EntryKind::Notice` 同样使用通用文本行展示，不含桌面富文本按钮卡片；TUI Workflows 面板（`host/src/tui/view/workflows.rs`）已在基线提交同步步骤状态/进度展示，Host API 埋点已覆盖 TUI 审批动作。
- **Website (`web/`)**：
  - 状态：**仅用户文档同步（营销页 UI 组件无此界面）**。
  - 原因：`web/app/components/` 与 `web/public/screens/` 中无工作流聊天内审批或 handoff 卡片展示；已最小更新用户指南 `web/content/docs/workflows.mdx` 说明桌面聊天内审批与结果摘要行为。

---

## 3. 合并前门禁清单

- [x] 已完整接收并落实产品设计官 UI 复核 notes（U1–U5 全项完成）。
- [x] 非 UI 返工全部就位：`durationMs`/`startedAt`/`endedAt` 统一、PostHog 全链路埋点、仓库文档同步、`dev-records` 四件套。
- [x] Host、Desktop、Playwright（含亮/暗双主题及 `390px` 窄宽截图亲眼复核）与 `repo-lint --staged` 在最终 commit 上实跑全绿（详细记录见 `test-evidence.md`）。
- [ ] 待独立验收官复验 **PASS**。
- [ ] 待用户明确授权后，按规则执行本地合并或推送动作。
