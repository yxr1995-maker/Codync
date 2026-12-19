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
- **Block 3（浏览器隔离 + 视口钳位）已收尾**（`4a2feac11`）：
  - `bot-browser.ts`：`usesIsolatedBrowser` 按端元数据判定（非本地电脑、云端 placement、`device === 'cloud'`、远端 Bot 地址 → 隔离浏览器；本地 Bot → 仅本地预览），移除 `resolveBrowserMode` 的切换/偏好分支；视口常量拆为宽 320..=1280、高 240..=800；`clampBrowserViewport` 同步更新。
  - `host-client.ts`：`browserOpen` / `browserResize` 请求前统一 `clampBrowserViewport`，缺省宽高按 1280×800 发送；Host 端能力未改。
  - `BrowserTab.tsx` / `browser-tab.css`：移除模式切换条与 userChoice 状态；隔离模式探测仅在自动判定为隔离浏览器时发起。
  - 验证：Desktop `npm run typecheck`、`npm run lint` 通过；`bot-browser.test.ts` 10 passed；全量 `npm test` 1528 passed。
- **Block 4（Markdown 裸 URL / 浅色链接 / 文本 Bot 徽章 / InlineAppFrame 安全条）已收尾**（`a6ca518ca`）：
  - `markdown-autolink.ts`、`markdown-inline.ts`：普通文本裸 `https?://` 自动链接；遇到空白、`<>`、CJK/全角标点（`\u3000-\u303f`、`\uff00-\uffef`）截断；剥离句末中英文标点并保留成对括号；跳过行内/围栏代码、已有 Markdown 链接与 `xhttps://`、`](` 等片段；Markdown 链接 label 不再递归 autolink。
  - `.md-link` 浅色主题可读性核对：`markdown.css` 使用 `color: var(--accent)` + 下划线，浅色 `--accent: #1a1c1f`、深色 `#dfdfdf`，无霓虹色，无需改动。
  - `bot-mentions.ts`、`Markdown.tsx`、`ChatRows.tsx`：普通文本按当前可见 Bot（`store.roster` 非 `plain`）动态渲染徽章，不写死名字；`@` 前缀不重复且徽章消费 `@`；最长优先、大小写不敏感；规避词内/邮箱/路径/URL/Markdown 链接地址/行内与围栏代码/链接 label；短名仅非词边界匹配；可见 Bot 重名不猜测；徽章保留头像与 `has-bot-accent`/`botAccentStyle`；回复气泡动态颜色 token 链（`botAccentClass`/`botAccentStyle` → `--bot-bubble-bg`）已核对未变。
  - `InlineAppFrame.tsx`、`inline-app-frame.css`、`inline-app-frame.test.ts`：展开按钮从 iframe 覆盖层移至独立安全条（`.inline-app-frame-actions` 静态 flex，无绝对定位/backdrop-filter），移除覆盖 iframe 的 `height` 参数。
  - 验证：Desktop `npm run typecheck`、`npm run lint` 通过；定向单测 27 passed；全量 `npm test` 1539 passed；`npm run build` 成功。
- **Block 3 审计既有前两提交（`2c72662d6`、`e03856a5d`）**：
  - Goal 1 核对通过：统一 Tasks/任务/任務（10 语种资源均含 `Tasks` 翻译）；群聊分段 `Overview | Tasks`；任务 tab 顶层无产物/文档上下文/工作区扫描；产物仅由 `documentsForTask` 归属具体任务，并在任务展开详情与该任务 thread tab 展示；5 个状态桶与筛选逐项对称且计数和恒等于总任务数；`Context N%`（中文`上下文 N%`）带 `contextLine` tooltip；无顶层工作区胶囊；`Routine (N)` 默认折叠；CSS 收敛。
  - Goal 2 核对通过：Host `list_files` 预览列表跳过嵌套 `.git` 仓库（根目录不跳过）、仓库元文档降权、先收集再按根目录/浅层/mtime/路径排序后截断、遍历上限 20000；`includeAll` 保持全量语义。`PreviewPanel` / `PreviewDocumentMenu` 先列会话相关文件（`Open documents` → `Chat gallery` → 折叠 `Workspace files`），移除无目标盲开首个文件；`LibraryView` 未改且保持完整产物/共享文件/附件浏览。
  - 发现 1 处遗漏并最小补修（`da259cf58`）：Preview picker 的 `Workspace files` 折叠区此前用 `files.length` 判断显示/计数，包含已被 Chat gallery 收录并在折叠列表过滤掉的校验文件；改为 `pickerWorkspaceFiles.length`，无剩余工作区文件时不显示该折叠区，并补充源码级单测断言。
- **最终验证与 E2E**（`da259cf58`、`ffd580fd6` 之后）：
  - Desktop：`npm run typecheck` 通过；`npm run lint` 无问题；定向单测 43/43（`preview-document-menu`、`preview-panel`、`session-flow`、`preview-workbench`、`b12-b13-css`）；全量 `npm test` 1539/1539；`npm run build` 成功。
  - Host：`cargo fmt --check` 通过；`cargo test api::workspace::tests` 17 passed（3138 filtered）；`host/src/api/workspace.rs` 在 clippy 输出中 0 诊断。仓库级 `cargo clippy --all-targets --message-format=short -- -D warnings` 仍因无关既有基线文件诊断退出 101（如 `src/agent/fallback/pool.rs`、`src/api/bots.rs`、`src/chat/work/liveness.rs`、`tests/turns_e2e.rs`），非本次改动引入。
  - E2E：worktree 自带 sandbox（`npm run dev -- --cdp`，headless，19306/CDP 29306）运行 `e2e/doc-workbench-visual-session.spec.ts` → 5 passed（30.3s）；仓库外隔离日志目录保存 10 张截图（浅/深、宽/窄 Tasks、1:1 steps、群聊气泡颜色、图片预览、窄屏批注）。为匹配新设计同步更新该 spec（`ffd580fd6`）：任务视图名 `Tasks`、工作区文件先展开折叠区、断言旧顶层文档上下文不再出现、补群组任务浅/深/窄截图。
  - 相关回归批次：`e2e/local-file-link.spec.ts` 通过；`e2e/mention-menu.spec.ts`、`e2e/file-preview.spec.ts`、`e2e/preview-workbench-ui1..3.spec.ts` 合计 6 个失败，均为既有/陈旧断言或与本分支未改模块（Composer mention 菜单、附件预览流程、主题 token、PanelPane 标签结构）相关；详情与精确期望/实际值见 `test-evidence.md`，未越界修改。
