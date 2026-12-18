# 测试证据与验证范围说明: `v2.64.3` 四线统一整合

- **最终验证策略**: 所有终态门禁（`bump-version`、`repo-lint`、Desktop `typecheck`/`lint`/`npm test`/`npm run build` + Playwright 定向 E2E、`cargo fmt`/`clippy`/`codync-agent`/Host 目标单测 + 13 组 `codync-host` E2E、隐私与状态扫描）均在**本记录提交后的最终 `HEAD` 提交上实跑**，完整原始日志与精确退出码/计数保存在隔离工作区报告 `<bot-workspace>/reports/fork-merge-v2643-report.md` 及日志目录 `<bot-workspace>/logs/fork-merge-v2643-20261218/`，不在仓库内预填尚未在最终 `HEAD` 运行的数值。
- **合并过程前置实跑确认（已通过，用于验证每次合并当步一致性）**:
  - `python3 tools/bump-version.py check` -> `2.64.3`（`EXIT=0`）
  - Step 1 (`569403a`)、Step 2 (`5ab648b`)、Step 3 (`13542a8`)、Step 4 (`f82fb2a`) 每步合入后均实跑 `cargo check --locked --workspace --tests`（全部 `EXIT=0`）
  - Step 4 合入后前置运行：Desktop `npm ci --prefer-offline`（因 `v2.64.3` 升级 ESLint 10 / `typescript-eslint@8.76.0` 离线缓存缺失 36 个 tarball，`--offline` 报 `ENOTCACHED`，改用 `--prefer-offline` 仅补拉缺失 dev 依赖）、`npm run typecheck`（`EXIT=0`）、`npm run lint`（`EXIT=0`）以及 `cargo clippy --locked --bin codync-host --tests`（确认已清理 `fallback/mod.rs`、`outbox.rs` 告警）
- **最终 `HEAD` 待实跑清单（Phase 3 执行）**:
  1. 版本一致性检查 `python3 tools/bump-version.py check`
  2. 仓库规范检查 `node tools/repo-lint.mjs`（区分本整合增量文件与既有上游文件）
  3. Desktop：`typecheck`、`lint`、`npm test`、`npm run build`（验证后清理未跟踪产物）及 7 项定向 Playwright E2E（独立端口 + 临时 `HOME` 沙盒）
  4. Rust / Host：`cargo fmt --all --check`、`cargo clippy --locked --bin codync-host --tests`、`codync-agent` 全量、`codync-host` 20 个核心单元作用域及 13 组 E2E 测试套件
  5. iOS / Android 工具链离线可用性核查
  6. `git diff 34daa9c..HEAD` 与 `git diff 5648b220d..HEAD` 隐私/密钥扫描与工作区 `git status --short` 洁净确认
