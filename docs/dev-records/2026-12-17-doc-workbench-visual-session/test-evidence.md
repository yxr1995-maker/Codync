# 测试与验收证据（Test Evidence）

- **被测分支**：`feat/doc-workbench-visual-session`
- **基线提交**：`5648b220d3253f04452781857a44a83a41fa8fa1`（`origin/main`）
- **最终代码提交**：`fddd0569eb95f2836ad2cfc2666c5b41624e4550`（本文档提交仅改动 `docs/dev-records/`）

---

## 一、提交 `fddd0569e`（最终代码状态）实跑验证命令与结果

### 1. Desktop 全量检查、单元测试与构建
- **命令**（工作目录 `apps/desktop`）：
  `npm run typecheck && npm run lint && npm test && npm run build`
- **退出码**：`0`
- **结果明细**：
  - `tsc --noEmit -p tsconfig.json`：通过，0 错误
  - `ESLint`：`No issues found`
  - `npm test`：**1507 passed / 1507 total**（0 failed，0 cancelled，0 skipped，6 suites，耗时 `35891.90ms`），涵盖：
    - `session-flow.test.ts`（4/4，含单聊子代理聚合、群容器活跃兜底、工作区未开页签文书上下文水合）
    - `bot-theme.test.ts`（按 Bot 着色 helper）、`bot-mentions.test.ts`（内联 `@Bot` 解析）
    - `scroll-restore.test.ts`（关闭预览恢复滚动偏移）
    - `preview-doc-utils.test.ts`（紧凑批注坐标夹紧与底边上翻）
    - `work.test.ts`（44+ 用例，含 `groupChats`/`outside` 状态判定）
    - `b12-b13-css.test.ts`（4px 间距网格、无负外边距、无填色加边框规范）
    - `workbench.test.ts` 与 `group-kanban-view.test.ts`（功能去重及既有契约未退化）
  - `electron-vite build`：主进程 `out/main/index.js`（3,523.21 kB）、预加载 `out/preload/index.js`（13.87 kB）、渲染器 `out/renderer/assets/index-DxeNLMyu.js`（8,082.18 kB）全部构建成功。

### 2. Host（Rust）格式校验与受影响模块单元测试
- **格式校验命令**：`(cd host && cargo fmt --all --check)`
- **退出码**：`0`
- **模块全量实跑命令**：
  `ulimit -n 4096; CARGO_TARGET_DIR=/tmp/codync-target-doc-visual-20261217 cargo test --manifest-path host/Cargo.toml --bin codync-host -- chat::`（及 `api::`、`hub::`）
- **退出码**：`0`
- **结果明细**：
  - `chat::`：**712 passed**，0 failed（含 `chat::work::tasks::tests::outside_follows_active_group_chat_replies_so_idle_direct_chat_never_reads_idle`、2 条 `outside` 用例、`chat::file_refs` 等，耗时 `37.87s`）
  - `api::`：**98 passed**，0 failed（含 `api::workspace` 15/15 含图片预览列表与读取用例、`api::bots` 含 7/7 `preview_attachment` 用例、`api::doc_revisions` 2/2、`api::docx_tools` 6/6，耗时 `3.02s`）
  - `hub::`：**37 passed**，0 failed（耗时 `0.55s`）

### 3. 仓库规范与多语言 JSON 清洁度检查
- **`git commit` 内置 `.githooks/pre-commit`**（含 `node tools/repo-lint.mjs --staged` 与 `(cd host && cargo fmt --all --check)`）：退出码 `0`（通过 `fddd0569e` 提交校验）。
- **`git diff --numstat 5648b220d -- apps/ios/Kit/Sources/CodyncKit/Resources/Languages/`**：10 门语言每份均为精确 `+125 / -1`，零整文件重排噪音。

---

## 二、无头 Electron Playwright E2E 实测（隔离沙盒 port 19303）

### 1. 本次核心交付套件：`e2e/doc-workbench-visual-session.spec.ts`
- **命令**（工作目录 `apps/desktop`）：
  `npx playwright test -c e2e/playwright.config.ts e2e/doc-workbench-visual-session.spec.ts`
- **运行对象**：与 `fddd0569e` 相同的 `src/`、`host/` 及 `e2e/doc-workbench-visual-session.spec.ts` 代码（`fddd0569e` 中此后仅在无关文件 `preview-workbench-ui3.spec.ts:185` 补充了一行 `// sleep-ok:` 注释以通过 `repo-lint`）。
- **退出码**：`0`
- **通过数**：**5 passed / 5 total**（0 failed，总耗时 `26.311s`）：
  1. `Doc Workbench: edit, diff restore, paged preview, draft/reference isolation with anchors, template fill, layout check & export` — 通过（覆盖编辑/基线红线对比恢复、白纸分页预览、Active Draft/Read-only Reference 隔离与对比引文、模板锁保护与填充生成、点击 Layout 自动切回 Pages 预览并打开版式检查抽屉、`previewExportDocx` ZIP 载荷校验）
  2. `Visual Session MVP (1:1 bot): aggregates subagent trace steps, bot color turn card & workspace image context preview` — 通过（覆盖未开 Preview 时水合 `Active Draft` / `Read-only` / 工作区图片上下文、子代理折叠步骤、Bot 主题色轮次卡）
  3. `Visual Session MVP (group): per-bot colored reply bubbles (light & dark), non-idle active member status & inline @mentions` — 通过（覆盖浅/深双主题下 `Crew` 橙色与 `Scout` 紫色区分气泡对比、内联 `@Bot` 徽章、`Crew` 显示 `1 working` / `Thinking...` 且群 Session Map 头部显 `Working` 而非 `Idle`）
  4. `Image click opens in-app PreviewPanel without annotation mis-trigger and closing restores chat scroll position` — 通过（覆盖滚动后点击聊天内 PNG 缩略图直接进 `PreviewPanel` 加载图片、无误弹批注编辑器、关闭后还原原阅读滚动位置）
  5. `Selection-only compact annotation popover: plain clicks do not trigger, selection shows clamped/flipped bar, clear & tab switch dismiss` — 通过（覆盖单击文本行零误触发、真实划词显示紧凑操作条与 `<=260x165` 批注浮窗、点选区外立即消失、窄视口底边 `data-placement="above"` 上翻防溢出、切 `Edit` 页签清零残留）

### 2. E2E 视觉截图证据（全部已用识图工具亲眼复核）
存放目录：`/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/doc-workbench-visual-20261217/`
- `e2e-01-doc-workbench.png`（260.8K）：DOCX 填充成稿、Draft slot / References、Compare 并排对照、Composer 源锚点链接与 Layout check 抽屉
- `e2e-02-session-map-1on1.png`（238.0K）：单聊 Session map、Document context（Draft/Reference/Image）与青色子代理折叠步骤树
- `e2e-03-group-bot-colors-light.png`（442.3K）：浅色模式群聊橙/紫多 Bot 回复气泡、内联 `@Bot` 与非空闲实时状态
- `e2e-04-group-bot-colors-dark.png`（392.6K）：深色模式高对比度多 Bot 着色气泡与列表 `1 working` 状态
- `e2e-05-group-session-map.png`（397.0K）：群聊 `Overview | Session map` 切换、头部显示 `Working`（进度 33%）及看板任务分配卡片
- `e2e-06-image-in-app-preview.png`（252.6K）：聊天内 PNG 点击直接切入右侧 `PreviewPanel` 图片预览，无批注误弹窗
- `e2e-07-compact-annotation-light.png`（317.4K）：420px 窄面板第 3 行划词弹出紧凑型批注浮窗，不遮正文且不横向溢出
- `e2e-08-annotation-narrow-flip.png`（203.5K）：900x560 窄矮视口第 22 行划词后自动向上翻转定位（`data-placement="above"`）

---

## 三、全量环境实跑局限与既有基线差异说明（如实记录）
1. **Host `codync-host` 完整 2571 用例套件**（早于 `fddd0569e` docs/fmt 调整在 `node tools/temp-home.mjs cargo test --manifest-path host/Cargo.toml --bin codync-host` 上运行，供审计参照）：
   - 2566 passed / **3 failed** / 2 ignored（耗时 `50.12s`），3 条失败均属**预存环境耦合用例**而非本次改动破坏：
     - `agent::auth::models::tests::reading_models_never_installs_an_agent`（宿主测试进程受当前 Agent 会话注入的 `acct-596f663a-...` 环境变量影响）
     - `agent::login_profiles::account::tests::a_registry_token_stays_signed_in_with_a_new_agy_on_path`（同上，环境存在 `agy` 活跃凭据）
     - `sandbox::tests::an_agent_doesnt_start_in_a_temporary_folder_or_one_it_writes_reached_through_a_link`（因本次隔离工作树本身位于 `/private/tmp/`，沙盒安全校验拒绝临时目录路径）
2. **Host `cargo clippy --all-targets -- -D warnings`**：
   - 在本机 `rust-1.97.0` 工具链下报告 63 条预存 lint 错误（如 `tests/plugins_e2e.rs` `allow_attributes`、`tests/turns_e2e.rs` `duration_suboptimal_units` 等）。本次所有改动涉及文件经逐行排查无新增 clippy 问题（唯一匹配的 `src/api/bots.rs:1210` `Fixture::said(&self)` 为基线 `main` 原有测试辅助方法）。
3. **既有基线 Playwright 用例（未改写基线断言）**：
   - `preview-workbench-ui1.spec.ts`、`preview-workbench-ui2.spec.ts`、`preview-workbench-ui3.spec.ts`、`panel-multi-tabs.spec.ts` 在较早期轮次并行跑批中受基线 `main` 既有演进影响（非本次回归）：
     - `UI-1` 仍按旧单页签临时覆盖模式断言 `.panel-tabs-row [role="tab"]` 为 `1`（当前 `main` 已采用多页签并行，实测包含 `Details` + 文档共 `2` 个）；
     - `UI-2`、`UI-3` 仍断言深色模式 `.panel-tab.on` 背景为旧版 `rgb(45, 45, 45)`（当前 `main` 使用 `--chat-button` = `rgb(48, 48, 48)`）；
     - `panel-multi-tabs.spec.ts` 断言新建浏览器页签地址栏为空 `""`，而当前 `main` / Chromium 默认载入 `chrome://new-tab-page/`。
4. **未本地运行项**：
   - `iOS`、`Android`、`TUI` 与桌面端打包包体（`npm run dist:*`）未在本工作树改动或实跑，已列于 `release-checklist.md`。
