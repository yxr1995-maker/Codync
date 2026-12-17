# 任务卡：Doc Workbench + 可视化会话 MVP 收口、交互缺陷修复与全链路 E2E 交付

- **分支**：`feat/doc-workbench-visual-session`
- **隔离 Worktree**：`/private/tmp/codync-wt-doc-visual-20261217`
- **基线提交**：`origin/main` = `5648b220d3253f04452781857a44a83a41fa8fa1`
- **当前状态**：已完成独立验收返工修复（UI 设计语言门禁、CSS 门禁回归单测、`annotationLocation` 本地化、E2E 路径隔离与动画等待、发布口径对齐），并已复跑通过全部 Desktop/Host/E2E 验收检查（详见 `test-evidence.md`）。

---

## 目标与优先级范围

### 1. 可视化会话 MVP 与多 Bot 主题色联动（最高优先级）
- 参考 Codex 会话可视化形态与 Grok Bot 参考图（`pasted-1797463039.png`、`pasted-1797463319.png`、`pasted-1797463457.png`），复用 `DetailsPanel` / `PANEL_VIEWS` 与 `SessionFlowView`（不新增重复画布、不破坏 `workbench.test.ts` 与 `group-kanban-view.test.ts` 去重约束）：
  - 展示单聊/群聊对话轮次、耗时、Token、可扩展子代理/工具调用明细（`nestedSteps`）、跨 Bot 协作（`handoffs` / `peers`）、以及工作区/对话文档上下文与跳转到预览；
  - 进入 `Session map` 时即从宿主机水合 `previewRoles` 与 `previewFiles`，确保即使尚未打开 `Preview` 页签也能直接看到 `Active Draft`、`Read-only` Reference、Locked Template 与图片产物；
  - **多 Bot 主题色回复气泡与 `@mention`**：基于 `avatarColor` 与 CSS `color-mix()` 实现按 Bot 自动变色的回复气泡（`.bubble.agent.has-bot-accent`、`.session-flow-turn-card.has-bot-accent`、`ConversationLinkRow`、`AuthorLabel`）与内联 `[BotAvatar] @Bot` 徽章（`.md-bot-mention`），适配浅色/深色双主题对比度，无填色卡片加边框问题。

### 2. 图片点击进入应用内预览 + 阅读滚动位置恢复
- 点击会话图片缩略图、图片卡片或文书上下文中的图片，直接打开应用内 `PreviewPanel` 并正确加载（不跳转外部应用、不卡在原地）；
- 宿主机 `api::workspace` 与 `api::bots::preview_attachment` 增加安全工作区/附件图片 MIME 识别与预览读取；
- 打开与关闭/切换右侧预览面板时记录并恢复原会话DOM滚动位置（`scroll-restore.ts`）。

### 3. 批注浮窗防误触发修复与紧凑自适应设计
- 参考 `pasted-1797462597.png` 修复点击文档行（`.preview-line`）即弹出批注窗的误触发 Bug，改为仅在**真实非空文本划词**（且拖拽起点/终点位于文档容器内）后显示轻量操作条 `.preview-selection-popover`；
- 普通点击、点击空白/图片、清除选区、窗口失焦、切换 Tab 或模式均立即清理浮窗/编辑器与残留选区；
- 紧凑 `.preview-comment-editor`（由 `294x208` 收缩为默认 `248x116` 自适应高度 `<=165px`），支持窄面板夹紧及底部溢出自动向上翻转（`data-placement="above"`）。

### 4. Bot 状态误显「空闲」（Idle）排查修复与回归测试
- 修复 `工程执行官` 等 Bot 在群聊回复或推进工作期间主列表/群成员/Session Map 仍显示 `空闲` 的状态不一致 Bug（覆盖 Host `group::chats`、`chat::work::tasks::outside`、`Hub::set_runtime` 与 Desktop `shared/work.ts`、`DetailsPanel.tsx`、`session-flow.ts`）。

### 5. 链接预览卡体验核查与文书 5 项能力核验
- 排查问题截图 `pasted-1797463398.png` 对应链路，核实 Codync 当前仓库并无 URL 元数据抓取/链接卡片实现，且自有图片展示已使用 `object-fit: contain`；记录发现、安全边界（SSRF/外链隐私）及跨端要求。
- 实测验证 Doc Workbench 5 项能力（本地编辑与 AI 改稿、版本基线红线对比恢复、分页白纸预览、Draft/Reference 读写隔离与源锚点引用、DOCX 模板锁/填充/版式检查与导出）。

---

## 最终验收口径
- Desktop：`npm run typecheck`、`npm run lint`、`npm test`、`npm run build` 全绿；`e2e/doc-workbench-visual-session.spec.ts` 在隔离无头 Electron 沙盒 5/5 全通并保存 `e2e-01`..`e2e-08` 截图经肉眼核查通过。
- Host：`cargo fmt --all --check`（以及在 `host/` 工具链下的 `cargo clippy`）与受影响模块（`api::workspace`、`api::bots`、`api::doc_revisions`、`api::docx_tools`、`chat::*`、`hub::*`）测试全绿。
- 仓库规范：`node tools/repo-lint.mjs --staged`、`.githooks/pre-commit`、`Languages/*.json` 仅包含精确新增键（无整文件重排噪音），`docs/dev-records/2026-12-17-doc-workbench-visual-session/` 四件套齐备。
