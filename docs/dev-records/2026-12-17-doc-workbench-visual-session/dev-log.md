# 开发日志：Doc Workbench 与可视化会话 MVP 收口、交互修复及多 Bot 主题色联动

- **工作分支**：`feat/doc-workbench-visual-session`
- **基线提交**：`5648b220d3253f04452781857a44a83a41fa8fa1`（`origin/main`）
- **日志与截图目录**：`/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/doc-workbench-visual-20261217/`

---

## 一、提交脉络
1. `dcb0aec5e`：`feat(doc-workbench): rebase v2 workbench onto latest main` — 从 v2 分支精准移植文书工作台 5 项能力（Rust + Desktop + 106 条多语言键），剥离旧并发改动与语言文件全量重排噪音。
2. `01ffba8c8`：`feat(visual-session): add unified session map view and flow model` — 在单聊 `PANEL_VIEWS` 与群聊 `Overview | Session map` 接入统一可视化会话面板（`SessionFlowView.tsx`、`session-flow.ts`、`session-flow.css`、`session-flow.test.ts` + 18 条多语言键）。
3. `fddd0569e`：`feat(doc-workbench,visual-session): complete MVP polish, preview, annotation, and active status fixes` — 完成可视化会话与 Codex/Grok 风格融合、多 Bot 主题色气泡/内联 `@mention`、图片内嵌预览与滚动条恢复、划词紧凑批注防误触、Bot 误显空闲修复、DOCX 版式按钮切回预览态修复及完整 E2E 交付。

---

## 二、视觉参考分析与设计取舍

| 参考图路径 | 借鉴亮点 | 本次舍弃与收敛方案（保持 Codync 设计体系） |
|---|---|---|
| `/Users/earan/.codync/bots/11739db4-51e4-4eba-a14d-82073b97692d/workspace/uploads/34857c8c-ee30-4779-aeb2-72b797e36003/pasted-1797463039.png` | Bot 提及使用 `[头像] @名称` 自然内嵌句流并按 Bot 区分强调色；发送/状态放在气泡外并弱化；圆角卡片舒适留白 | 放弃外置固定调色，全部复用 `shared/avatar-colors.ts` 的 `avatarColor` 与 `CSS color-mix()`（`11%` 浅色 / `15%` 深色），填色气泡严格不加 `border` |
| `/Users/earan/.codync/bots/11739db4-51e4-4eba-a14d-82073b97692d/workspace/uploads/d611ac2d-a575-48e0-a263-316334d7076f/pasted-1797463319.png` | 纵向时间流表达轮次顺序、角色区分、折叠步骤明细与独立引用/文书卡片 | 不新造独立画布页面，直接落在既有 `DetailsPanel` 的 `Session map` 页签，支持 `All / Active / Attention / Done` 筛选与 `Show more turns` 折叠 |
| `/Users/earan/.codync/bots/11739db4-51e4-4eba-a14d-82073b97692d/workspace/uploads/c8eb672a-ea57-4008-9891-91978141d55e/pasted-1797463457.png` | 区分发言者的柔和对话气泡、轻量跨 Bot 协作状态条、紧凑操作按钮 | 通过 `resolveEntrySpeakerBot` + `botAccentStyle` 自动给每个 Bot 回复、Session Map 轮次卡及协作手递手徽章着色 |
| `/Users/earan/.codync/bots/11739db4-51e4-4eba-a14d-82073b97692d/workspace/uploads/2e520d71-e8aa-4624-949b-3b5c0be3c126/pasted-1797462597.png` | 选区上方/下方轻量紧凑操作条、高内聚不遮正文 | 放弃原 `294x208` 固定大批注框；改为仅在非空文本划词后出现紧凑 `PreviewSelectionPopover` + 默认 `248x116` 自适应 `.preview-comment-editor`（容器内夹紧且近底边自动 `data-placement="above"` 上翻） |
| `/Users/earan/.codync/bots/11739db4-51e4-4eba-a14d-82073b97692d/workspace/uploads/46f425b8-ed0f-4149-8dc8-a319ff6351ae/pasted-1797463398.png` | 外部 X 链接卡片空白摘要 + 右侧强裁切截图现象核查 | 经全库核查，该图实为 Grok Bot 截图；Codync 当前仓库不存在 URL 元数据抓取或外链卡片组件，且自有图片展示已用 `object-fit: contain` |

---

## 三、核心架构与问题根因记录

### 1. Bot 误显「空闲」（Idle）真实根因与修复
- **根因**：
  1. Host `host/src/chat/work/tasks.rs` 的 `outside(hub, cfg, chat)` 只读取 `open` 后台任务与 `chat.status`，当群成员正在响应 `@Bot` 群聊回合（`group::chats::working_runtimes` 活跃）但 1:1 对话空闲时，成员 `outside` 过早返回 `Idle`。
  2. `host/src/hub.rs` 中 `Hub::set_runtime` 处理 `is_group_chat_id(id)` 分支时只广播群本身状态，漏掉调用 `self.outside_changed(&owner)` 更新成员 Bot 的外部活跃态。
  3. Desktop `apps/desktop/src/shared/work.ts`（`botStatusGroup`、`rosterLine`、`summaryLine`）、`DetailsPanel.tsx`（`GroupMembersList`）及 `session-flow.ts`（群容器的 `summary.botStatus`）在部分条件分支未将 `groupChats` 与群成员/任务活跃态合并判定。
- **修复**：
  - 在 `host/src/chat/group/chats.rs` 抽离 `pub fn working_runtimes`，并在 `tasks::outside` 中合并判定 `BotStatus::Working` / `BotStatus::NeedsYou` 及最早 `started_at`；`Hub::set_runtime` 为群对话同步触发 `outside_changed(&owner)`。
  - Desktop 同步收敛 `work.ts`、`DetailsPanel.tsx` 与 `session-flow.ts`，确保单聊空闲但群内/后台活跃时 UI 列表、群成员表与 `Session map` 状态胶囊均实时显示 `Working` / `1 working` / `Thinking...`。

### 2. 图片点击应用内预览 & 滚动位置恢复
- **Host**：`host/src/api/workspace.rs` 新增 `pub(crate) fn image_mime`，让 `preview_kind`、`list_files`、`read_preview` 安全支持常见图片（`.png` / `.jpg` / `.webp` / `.gif` / `.bmp` / `.ico` / `.avif`），同步更新 `include_all_lists_workspace_files_skips_ignored_and_enforces_bounds` 与新增 `workspace_preview_supports_images_for_listing_and_reading` 断言；`host/src/api/bots.rs` 在 `preview_attachment` 复用 `image_mime` 返回 `kind: "image"`、`mimeType` 与 base64 数据。
- **Desktop**：`Attachments.tsx`、`FileDownloadCard.tsx`、`ChatRows.tsx`、`ChatView.tsx` 与 `PreviewPanel.tsx` 将图片点击统一接入 `openAttachment` / `openPreviewPath`，加载 `.preview-image-stage`；`scroll-restore.ts`、`ChatLog.tsx` 与 `ChatView.tsx` 通过 `preserveScroll={panelOpen || covered}` 按 `chatKey` 记录并在退出预览时恢复原阅读位置。

### 3. 批注误触发、文书上下文 Rail 与布局检查切回联动
- **防误触发与紧凑设计**：移除 `.preview-line` 单击打开 `.preview-comment-editor` 的事件；在 `PreviewPanel.tsx`、`DocxPreviewStage.tsx`、`PdfPreviewCanvas.tsx` 实现严格非空文本选区捕获（加上 `-webkit-user-select: text` 与 `docMouseDownInsideRef` 窗口边界 `mouseup` 兜底），并在 `selectionchange`、外部 `pointerdown`、失焦及切换文档/模式时立即清除。`PreviewToolbar.tsx` 与 `preview-doc-utils.ts` 实现容器级坐标夹紧及上下自动翻转，`preview-stage.css` 对齐 Codync 4px 网格规范（`b12-b13-css.test.ts` 通过）。
- **文书上下文联动修复**：
  - `SessionFlowView.tsx` 挂载时主动请求 `client.previewRoles` 与 `client.previewFiles`，并用 `roleSignature` 失效依赖解决单例 `PreviewWorkbench` `useMemo` 缓存不刷新问题，使未打开 `Preview` 时 `Session map` 的 `Document context` 也能立即列出 Draft / Reference / Template / 图片。
  - `PreviewPanel.tsx` 的 `DocContextRail` 与 `comparePartner` 同步合入 `workbench.roles` 与模板列表，避免未开页签的 Reference/Template 从上下文栏隐身。
  - `PreviewPanel.tsx` 中 `handleRunLayoutCheck` 在打开版式抽屉时同步 `setDocMode('preview')`，修复在 `Edit paragraphs` 视图点击 `Layout` 后抽屉被隐藏的逻辑缺陷。

### 4. 链接预览卡核查结论（未引入未经评审的网络抓取）
- 核查 `apps/desktop/src/shared/links.ts`、`Markdown.tsx` 及 `host/src/api/`：Codync 当前没有任何 URL/OG 元数据抓取或富链接卡片代码，外链仅作为普通 `<a class="md-link">` 渲染。
- 外链抓取涉及 Host SSRF 防护、域名策略/隐私同意、PostHog 埋点及四端（iOS/Android/Desktop/TUI）同步渲染，遵循保守收口原则未在无设计授权下私自引入外部抓取服务，已在 `release-checklist.md` 单列说明；本端既有图片展示已确认为 `object-fit: contain` 无裁切问题。

---

## 四、主要变更文件清单
- **Host (Rust)**：
  - `host/src/api/workspace.rs`、`host/src/api/bots.rs`
  - `host/src/chat/group/chats.rs`、`host/src/chat/work/tasks.rs`、`host/src/hub.rs`
- **Desktop (TypeScript / React / CSS)**：
  - 共享与主题：`apps/desktop/src/shared/avatar-colors.ts`、`apps/desktop/src/shared/work.ts`、`apps/desktop/src/renderer/lib/theme.ts`、`apps/desktop/src/renderer/lib/bot-theme.ts`、`apps/desktop/src/renderer/styles/theme.css`
  - 会话视图与多 Bot 气泡：`apps/desktop/src/renderer/views/chat/{Markdown.tsx,ChatRows.tsx,ConversationLinkRow.tsx,ThreadChat.tsx,bot-mentions.ts,markdown.css,chat.css,DetailsPanel.tsx}`
  - 可视化会话：`apps/desktop/src/renderer/views/chat/{session-flow.ts,SessionFlowView.tsx,session-flow.css}`
  - 图片预览、滚动恢复与批注/文书收口：`apps/desktop/src/renderer/views/chat/{Attachments.tsx,FileDownloadCard.tsx,ChatView.tsx,ChatLog.tsx,scroll-restore.ts,PreviewPanel.tsx,PreviewToolbar.tsx,DocxPreviewStage.tsx,PdfPreviewCanvas.tsx,preview-doc-utils.ts,preview-panel.css,preview-stage.css}`
  - 单元测试与 E2E：`apps/desktop/src/shared/work.test.ts`、`apps/desktop/src/renderer/lib/bot-theme.test.ts`、`apps/desktop/src/renderer/views/chat/{bot-mentions.test.ts,scroll-restore.test.ts,session-flow.test.ts,preview-doc-utils.test.ts}`、`apps/desktop/e2e/doc-workbench-visual-session.spec.ts`、`apps/desktop/e2e/preview-workbench-ui3.spec.ts`
