# 测试与验收证据（Test Evidence）

- **被测分支**：`feat/doc-workbench-visual-session`
- **基线提交**：`5648b220d3253f04452781857a44a83a41fa8fa1`（`origin/main`）
- **历史基线提交**：`dcb0aec5e`、`01ffba8c8`、`fddd0569e`、`ad4bb5b96`（当前在其上完成返工修复并全量复验）

---

## 一、返工后实跑验证命令与结果

### 1. Desktop 全量检查、单元测试与构建
- **命令**（工作目录 `apps/desktop`）：
  `npm run typecheck && npm run lint && npm test && npm run build`
- **退出码**：`0`
- **结果明细**：
  - `tsc --noEmit -p tsconfig.json`：通过，0 错误
  - `ESLint`：`No issues found`
  - `npm test`：**1509 passed / 1509 total**（0 failed，0 cancelled，0 skipped，6 suites，耗时 `34044.31ms`），涵盖：
    - `b12-b13-css.test.ts`（覆盖 `session-flow.css`、`preview-panel.css` Doc Workbench 区域与 `SessionFlowView.tsx` / `PreviewPanel.tsx` / `DocWorkbenchPanels.tsx` 设计语言门禁与原生控件复用断言）
    - `preview-annotations.test.ts`（含 `annotationLocation` 与 `visualKindLabel` 中英文 l10n 本地化断言）
    - `session-flow.test.ts`（单聊子代理聚合、群容器活跃兜底、工作区未开页签文书上下文水合）
    - `bot-theme.test.ts`、`bot-mentions.test.ts`、`scroll-restore.test.ts`、`preview-doc-utils.test.ts`、`work.test.ts`、`workbench.test.ts`、`group-kanban-view.test.ts`
  - `electron-vite build`：主进程 `out/main/index.js`（3,523.21 kB）、预加载 `out/preload/index.js`（13.87 kB）、渲染器 `out/renderer/assets/index-fRUir0Zz.js`（8,081.01 kB）全部构建成功。

### 2. Host（Rust `1.99.0` 工具链）格式校验与受影响模块单元测试
- **格式校验命令**：`(cd host && cargo fmt --all --check)`
- **退出码**：`0`
- **模块实跑命令**（隔离 `CARGO_TARGET_DIR`、`unset CODYNC_HOME CODYNC_BOT CODYNC_AGENT_ACCOUNT`、`ulimit -n 4096`、`node tools/temp-home.mjs`）：
  `node tools/temp-home.mjs cargo test --manifest-path host/Cargo.toml --bin codync-host -- <module>::`
- **退出码**：`0`
- **结果明细**：
  - `hub::`：**37 passed**，0 failed（耗时 `0.56s`）
  - `api::`：**98 passed**，0 failed（含 `api::workspace`、`api::bots`、`api::doc_revisions`、`api::docx_tools`，耗时 `2.75s`）
  - `chat::`：**712 passed**，0 failed（含 `chat::work::tasks`、`chat::group::chats` 等，耗时 `34.84s`）

### 3. 仓库规范、多语言 JSON 与版本核查
- **`git commit` 内置 `.githooks/pre-commit`**（含 `node tools/repo-lint.mjs --staged` 与 `(cd host && cargo fmt --all --check)`）：退出码 `0`
- **`git diff --numstat 5648b220d..HEAD -- apps/ios/Kit/Sources/CodyncKit/Resources/Languages/`**：10 门语言每份均为精确 `+125 / -1`，零整文件重排噪音。
- **个人路径 / UUID 扫描**（全分支跟踪与未跟踪文件排除既有记录目录）：0 命中。
- **版本一致性检查**：`python3 tools/bump-version.py check` 退出码 `0`（当前 6 处配置均为 `2.64.0`，与 tag `v2.64.0` 一致；按 `AGENTS.md` 于合入 `main` 前最后一步再执行 `minor` 递增至 `2.65.0`）。

---

## 二、无头 Electron Playwright E2E 实测（隔离沙盒 port 19303 / CDP 29303）

### 1. 本次核心交付套件：`e2e/doc-workbench-visual-session.spec.ts`
- **命令**（工作目录 `apps/desktop`）：
  `CODYNC_E2E_SHOTS_DIR=<artifacts-dir> npx playwright test -c e2e/playwright.config.ts e2e/doc-workbench-visual-session.spec.ts`
- **退出码**：`0`
- **通过数**：**5 passed / 5 total**（0 failed，总耗时 `35.4s`）：
  1. `Doc Workbench: edit, diff restore, paged preview, draft/reference isolation with anchors, template fill, layout check & export` — 通过（8.3s）
  2. `Visual Session MVP (1:1 bot): aggregates subagent trace steps, bot color turn card & workspace image context preview` — 通过（8.6s）
  3. `Visual Session MVP (group): per-bot colored reply bubbles (light & dark), non-idle active member status & inline @mentions` — 通过（3.7s）
  4. `Image click opens in-app PreviewPanel without annotation mis-trigger and closing restores chat scroll position` — 通过（2.0s）
  5. `Selection-only compact annotation popover: plain clicks do not trigger, selection shows clamped/flipped bar, clear & tab switch dismiss` — 通过（2.6s）

### 2. E2E 视觉截图证据（返工后重新生成并逐张复核）
截图目录由环境变量 `CODYNC_E2E_SHOTS_DIR` 指定（未设时回退到 Playwright `testInfo.outputPath('shots')`），不在仓库内硬编码本地路径：
- `e2e-01-doc-workbench.png`（273K）：DOCX 填充成稿、原生 `TabChoice` 模式切换、`Draft slot` / `References` Sentence case 标签、PDF 分页预览、右侧 `Reference ref-source.md`、底部全宽 `Layout check` 抽屉与导出提示
- `e2e-02-session-map-1on1.png`（249K）：单聊 `Session map`（原生 `CardSection` / `ValueRow` 无边框色阶分层、`Document context`、`Execution steps` 子代理折叠树）
- `e2e-03-group-bot-colors-light.png`（549K）：浅色模式群聊多 Bot 柔和气泡、内联 `@Bot` 与 `Crew` 非空闲 `Thinking...` 状态
- `e2e-04-group-bot-colors-dark.png`（396K）：深色模式高对比度多 Bot 着色气泡与列表 `1 working` 状态
- `e2e-05-group-session-map.png`（405K）：群聊 `Session map`（`Working` 中性胶囊、中性 `--accent-fill` `ProgressBar` 33%、`Group goal` 与 `Tasks` 卡片列表）
- `e2e-06-image-in-app-preview.png`（261K）：等待 `.side-panel` 滑入过渡完全结束（`right: 0px`）后完整入镜的右侧 `PreviewPanel` 图片预览，右侧无裁切、无批注误弹窗
- `e2e-07-compact-annotation-light.png`（319K）：英文 UI 下第 3 行划词弹出紧凑批注浮窗，定位标签显示英文 `Line 3`（无中英混排）
- `e2e-08-annotation-narrow-flip.png`（203K）：窄视口第 22 行划词后自动向上翻转（`data-placement="above"`），定位标签显示英文 `Line 22`

---

## 三、既有基线测试局限与说明（返工前全量基线实测供审计参照）
1. **Host `codync-host` 完整 2571 用例套件**（早于 `fddd0569e` docs/fmt 调整在 `node tools/temp-home.mjs cargo test --manifest-path host/Cargo.toml --bin codync-host` 上运行）：2566 passed / 3 failed / 2 ignored，3 条预存失败为沙盒 `/private/tmp/` 路径限制与宿主 Agent 登录环境变量耦合项，均非本次改动回归。
2. **Host `cargo clippy --all-targets -- -D warnings`**：`rust-1.97.0` 基线即存在 63 条历史 lint，本分支修改未新增问题。
3. **既有基线 Playwright 用例（`preview-workbench-ui1/2/3.spec.ts`、`panel-multi-tabs.spec.ts`）**：早期基线跑批受 `main` 既有多页签 / 新配色 / Chromium 新标签页演进影响，本次未修改基线规格断言。
4. **未本地运行项**：`iOS`、`Android`、`TUI` 与桌面端打包包体（`npm run dist:*`）未在本工作树改动或实跑，已作为桌面 MVP 豁免/后续项列于 `release-checklist.md`。
