# 测试证据汇总: `fix/tasks-tab-preview-links-ui`

- **日期**: 2026-12-19
- **Worktree**: `/private/tmp/codync-wt-tasks-ui-fixes-20261219`
- **分支**: `fix/tasks-tab-preview-links-ui`
- **回滚基线**: `00a5e864d8599812698de0fea10edde336f79d6a`
- **原始日志/截图**: `<isolated-logs>/20261219-tasks-tab-ui-fixes/`（仓库外；截图 10 张）

## Desktop

- `cd apps/desktop && npm run typecheck` → exit 0（`tsc --noEmit -p tsconfig.json`，无输出）。
- `cd apps/desktop && npm run lint` → exit 0（`ESLint: No issues found`）。
- 定向单测：
  `node ../../tools/temp-home.mjs node --import ../../tools/temp-home-guard.mjs --test --experimental-strip-types src/renderer/views/chat/preview-document-menu.test.ts src/renderer/views/chat/preview-panel.test.ts src/renderer/views/chat/session-flow.test.ts src/renderer/views/chat/preview-workbench.test.ts src/renderer/views/chat/b12-b13-css.test.ts`
  → 43 tests，43 pass，0 fail。
- `cd apps/desktop && npm test` → 1539 tests，1539 pass，0 fail，0 skipped（36.65s）。
- `cd apps/desktop && npm run build` → exit 0（main / preload / renderer 构建完成）。
- E2E（worktree 自带 sandbox，`npm run dev -- --cdp`，headless，19306 / CDP 29306）：
  `CODYNC_E2E_SHOTS_DIR=<isolated-logs>/20261219-tasks-tab-ui-fixes npx playwright test -c e2e/playwright.config.ts e2e/doc-workbench-visual-session.spec.ts --output <仓库外输出目录> --reporter=line`
  → 5 passed（30.3s）。截图：`e2e-01-doc-workbench.png`、`e2e-02-session-map-1on1.png`、`e2e-03-group-bot-colors-light.png`、`e2e-04-group-bot-colors-dark.png`、`e2e-05-group-session-map.png`、`e2e-05b-group-session-map-dark.png`、`e2e-05c-group-session-map-narrow.png`、`e2e-06-image-in-app-preview.png`、`e2e-07-compact-annotation-light.png`、`e2e-08-annotation-narrow-flip.png`。截图通过像素采样确认 05b 为深色（角落 rgb 28,28,28）、05c 为浅色且窄屏（1840×1280）。
- 相关回归批次：
  `npx playwright test -c e2e/playwright.config.ts e2e/local-file-link.spec.ts e2e/mention-menu.spec.ts e2e/file-preview.spec.ts e2e/preview-workbench-ui1.spec.ts e2e/preview-workbench-ui2.spec.ts e2e/preview-workbench-ui3.spec.ts --reporter=line`
  → 1 passed（`local-file-link.spec.ts`），6 failed（均为本分支未触及的陈旧/既有断言；`mention-menu` 单独重跑仍 2 failed）：
  - `e2e/file-preview.spec.ts:7`：`getByRole('dialog').locator('.file-preview-text')` 期望包含脚本文本，元素未找到。
  - `e2e/mention-menu.spec.ts:41` / `:147`：`getByRole('listbox', { name: 'Members' }).getByRole('option')` 期望 2，实际 0。
  - `e2e/preview-workbench-ui1.spec.ts:22`：`.panel-tabs-row [role="tab"]` 期望 1，实际 2。
  - `e2e/preview-workbench-ui2.spec.ts:313` / `e2e/preview-workbench-ui3.spec.ts:411`：`.panel-tab.on` 背景色期望 `rgb(45, 45, 45)`，实际 `rgb(48, 48, 48)`。
  - 说明：分支 diff 不含 Composer mention 菜单、附件预览点击流程、`preview-workbench`/`PanelPane` 标签结构与 `theme.css`/`details-panel.css` 的 `.panel-tab.on` token，失败不属于本次改动，按约束不越界修改。

## Host

- `cd host && cargo fmt --check` → exit 0。
- `cd host && cargo test api::workspace::tests` → 17 passed，3138 filtered out（1.32s）。
- `cd host && cargo clippy --all-targets --message-format=short -- -D warnings` → exit 101，均为无关既有基线诊断（如 `src/agent/fallback/pool.rs:389`、`src/api/bots.rs:1210`、`src/chat/work/liveness.rs:388`、`tests/turns_e2e.rs:207` 等）；日志中 `workspace.rs` 匹配 0 条，本分支唯一 Host 改动文件 `host/src/api/workspace.rs` 无诊断。

## 未运行项及原因

- 全量 E2E 套件与其余 Playwright specs 未运行：仅运行与改动直接相关的 workbench/visual-session 与预览/链接回归批次；其余失败项见上，均为既有陈旧断言。
- iOS / Android / TUI 未构建测试：不是缺失核对，而是本分支改动为 Desktop 专属预览/任务/Markdown UI 与仅被 Desktop 调用的 Host `list_files` 预览排序；对应客户端无等价组件与调用方，无需改动。
- 打包 / 替换 App / 提 PR / push / merge / DB Schema：按任务红线禁止，未运行（`SCHEMA=18` 未改，版本保持 `2.64.3`）。
