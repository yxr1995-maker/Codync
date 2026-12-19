# 发版与合入检查清单: `fix/tasks-tab-preview-links-ui`

- **日期**: 2026-12-19
- **分支 / Worktree**: `fix/tasks-tab-preview-links-ui`（`/private/tmp/codync-wt-tasks-ui-fixes-20261219`）
- **基线**: `00a5e864d8599812698de0fea10edde336f79d6a`（未推送）

## 1. 版本号与安全红线

- [x] 版本保持 `2.64.3`（`host/Cargo.toml`、`apps/desktop/package.json` 未改）
- [x] 未合并、未 push、未打包、未替换应用、未提 PR、未新开 worktree、未触碰正式 DB/配置、未修改 DB Schema（`SCHEMA=18` 未改）
- [x] 仓库 diff 与开发记录无个人主目录路径 / Bot UUID / 密钥

## 2. 跨端影响核查

- [x] **Desktop**（`apps/desktop`）：本次全部 UI 改动落点（Tasks tab、Preview picker/菜单、浏览器隔离与视口钳位、Markdown autolink/mention 徽章、InlineAppFrame 安全条）；`npm run typecheck`、`npm run lint`、`npm test`（1539/1539）、`npm run build` 通过；Playwright workbench/visual-session 5/5 通过并产出仓库外浅/深、宽/窄截图。
- [x] **Host**（`host/src/api/workspace.rs`）：仅 `list_files` 预览列表去污染/排序/遍历上限；`cargo fmt --check`、`cargo test api::workspace::tests`（17/17）通过，改动文件 clippy 0 诊断；仓库级 clippy 基线既有无关诊断见 `test-evidence.md`。
- [x] **iOS / Android / TUI**：核对无对应 `previewFiles` / `workspace.listFiles` 消费者与 Tasks tab/Preview picker 等价组件，本分支不改动。
- [x] **Web**：公开站点未展示本次内部任务详情/预览列表/浏览器模式细节；10 语种词典中 `Tasks` / `Context` 等既有翻译已核对，无新增 i18n key 需同步。
- [x] **E2E 说明**：已运行主相关 spec 与 `local-file-link`；其余相关批次中的 6 个失败为未触及模块的既有陈旧断言，已记录精确命令、期望/实际与原因，未越界修改。
- [x] **回滚基线**：`00a5e864d8599812698de0fea10edde336f79d6a`
