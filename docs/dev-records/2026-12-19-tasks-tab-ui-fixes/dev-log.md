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
- **Block 2（资料库/预览去污染）已落地**（前 2 项改完）：
  - Host `workspace.rs`：`list_files` 预览模式（`!includeAll`）跳过含 `.git`（文件或目录）的嵌套仓库子目录（根目录永不跳过），将 `AGENTS.md`/`CLAUDE.md`/`CODE_OF_CONDUCT.md`/`CONTRIBUTING.md`/`LICENSE*`/`SECURITY.md` 降权到普通文件之后；先收集再到排序（普通文件优先、根目录浅层优先、同层按 mtime 倒序、路径稳定 tie-break）后截断到 `MAX_PREVIEW_FILES`；遍历入口上限 `MAX_WORKSPACE_WALK_ENTRIES=20000`，超限时 `truncated=true`。`includeAll` 全量扫描（Composer `@`）保持原有过滤/排序/截断语义。
  - `PreviewPanel.tsx`：移除加载后自动 `setActivePath(result.files[0])`；空预览页签先列 `Chat gallery`（本对话附件/产物/verifiedFiles/视觉卡），`Workspace files (N)` 改为默认折叠按钮（`aria-expanded`），展开后才显示工作区文件与截断提示；工作区文件不再重复展示已在对话画廊中的 verifiedFile。
  - `preview-document-menu.ts`：菜单顺序改为 `Open documents` → `Chat gallery` → `Workspace files`（折叠二级 submenu，含数量/截断/错误提示），本对话文件不再被同名工作区文件遮蔽；与 PreviewPanel 分区标题一致。
  - `LibraryView.tsx` 核对完成：仍为「本对话 Artifact + 消息共享文件/附件」全量浏览入口，无重复入口或明显展示瑕疵，未改动。
  - 测试：Host `api::workspace::tests::` 17 passed（含新增嵌套 `.git`/meta 降权/root 优先/600s mtime/遍历上限及 `includeAll` 不受影响）；Desktop `preview-document-menu.test.ts`、`preview-panel.test.ts`、`workbench.test.ts`、`b12-b13-css.test.ts` 33 passed。
