# 隔离开发日志: `fix/tasks-tab-preview-links-ui`

- **Worktree**: `/private/tmp/codync-wt-tasks-ui-fixes-20261219`
- **分支**: `fix/tasks-tab-preview-links-ui`
- **基线**: `00a5e864d8599812698de0fea10edde336f79d6a`
- **原始日志/截图**: `<isolated-logs>/20261219-tasks-tab-ui-fixes/`（仓库外，不提交）

## 里程碑记录

- **定位完毕**：已核对 Host `workspace.rs list_files`、`browser/mod.rs` 视口边界、Desktop `SessionFlowView`/`session-flow.ts`、`PreviewPanel`、`PreviewDocumentMenu`、`Bot`/`BotStore` 端元数据、Markdown inline/block、`bot-mentions`、`InlineAppFrame` 与现有测试/设计门禁；依赖已通过 `npm ci --prefer-offline` 安装。
- **Block 1（Tasks tab）已落地**：
  - `session-flow.ts`：移除全局文档上下文/工作区扫描；`SessionFlowDocumentNode` 仅挂在具体任务的 `documents` 上（按 `entry.data.task` / `entry.data.thread.id` 归属）；统计桶调整为 `activeCount(working+waiting)`、`needsYouCount`、`failedCount`、`stoppedCount`、`doneCount`，总和恒等于 `totalTasks`；筛选改为 `all | active | needsYou | failed | stopped | done`，与统计逐项对称。
  - `SessionFlowView.tsx`：标题/视图标签统一为 Tasks，移除 `previewRoles`/`previewFiles` 调用；任务行上下文改用 `Context N%` + `contextLine` tooltip；工作区胶囊移入任务展开详情；新增任务展开详情展示产物/文件并可打开；例行任务默认折叠 `Routine (N)`；统计展示 5 个对称桶。
  - `DetailsPanel.tsx` / `panel-layout.ts`：群聊分段与面板视图统一为 `Tasks`；10 语种字典中 `Tasks` 标签同步为任务/任務。
  - `session-flow.css`：收敛为轻量分隔与弱提示层级，满足 4px 网格与 fill+border 门禁。
  - 单测：`session-flow.test.ts` 覆盖对称计数/筛选、任务归属产物、无顶层 `contexts`、例行任务分组、Tasks tab/任务详情/thread tab 产物归属；`b12-b13-css.test.ts` 通过。
