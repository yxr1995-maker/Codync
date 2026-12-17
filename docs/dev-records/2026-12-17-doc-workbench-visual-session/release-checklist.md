# 发布与合并前检查清单（Release Checklist）

- **源分支 / Worktree**：`feat/doc-workbench-visual-session`（`/private/tmp/codync-wt-doc-visual-20261217`，快进前 HEAD `d9304282211698356f17dddd9d3f10a580f105b8`）
- **本地整合分支 / Worktree**：`integration/doc-workbench-visual-session`（`/tmp/codync-wt-integration-doc-visual`，在 `5648b220d` 基线上 `--ff-only` 合并；未触碰被外部脏检出占用的本地 `refs/heads/main` @ `d0d40c605`，未执行 `git push`）
- **基线提交**：`5648b220d3253f04452781857a44a83a41fa8fa1`（`origin/main`）

---

## 一、跨端范围与平台影响边界
- **本次实际覆盖并验证的端**：
  - **Rust Host (`host/`)**：图片工作区/附件预览支持（`api::workspace`、`api::bots`）与群聊活跃态外部状态一致性修复（`chat::group::chats`、`chat::work::tasks`、`hub`）。
  - **Desktop (`apps/desktop/`)**：Doc Workbench 5 项能力、统一可视化会话面板（`Session map`）、按 Bot 主题色回复气泡与 `@mention`、图片点击内嵌预览与滚动恢复、严格划词触发紧凑批注浮窗、成员活跃状态同步。
- **未改动/待跨端评估的范围（遵循 `AGENTS.md` 跨端约定，已在本清单透明列出）**：
  - **iOS (`apps/ios/`)、Android (`apps/android/`)、Terminal UI (`host/src/tui/`) — 用户已明确拍板豁免（本次不做移动端）**：用户已明确决定本次仅做桌面端（含配套 Host 能力），手机端（`iOS` / `Android`）与 `TUI` 本次不做；上述三端未引入源码改动也未本地构建/真机跑测。后续若另立项同步跨端能力，再单开 PR 实现与验收。
  - **网站截图 (`web/`)**：待桌面端 UI 与交互经用户评审定型后，再统一更新官网截图与演示组件（`web/public/screens/`、`web/app/components/`）。
  - **链接预览卡（外链 OG/Twitter 摘要抓取）**：当前仓库尚无外链抓取能力（见 `dev-log.md`），需待安全/隐私策略（SSRF 防护、域名开关）与四端 UX 定案后另开需求落地，本次不包含未审计的外链爬虫。
  - **多语言文件 (`apps/ios/Kit/Sources/CodyncKit/Resources/Languages/*.json`)**：经 `git diff --numstat 5648b220d..HEAD` 确认仅包含 `dcb0aec5e` 与 `01ffba8c8` 精确新增键（10 门语言每份 `+125 / -1`），无整文件重排噪音；新增批注按钮文案 `Copy` 等已复用现有词典键。

---

## 二、合并前前置门禁
- [x] Desktop：`npm run typecheck`、`npm run lint`、`npm test`、`npm run build` 全通
- [x] Desktop E2E（隔离无头沙盒）：`doc-workbench-visual-session.spec.ts` 5/5 全通，且 `e2e-01`..`e2e-08` 8 张视觉证据截图全部经人工识图核查
- [x] Host：`cargo fmt --all --check`、`cargo build`、改动所涉模块 `chat::` / `api::` / `hub::` 全通
- [x] 仓库规范：本地改动文件的 `repo-lint` 与 `Languages/` diff 清洁校验通过
- [x] 未触碰禁用红线（未触碰外部脏主检出、未合入 `main`/`dev`、未 `git push`、未覆盖 `/Applications/Codync.app`、未写生产 `~/.codync/codync.db`、未占用生产端口 `19222`）
- [x] 仓库零个人路径与 bot UUID 泄露（`doc-workbench-visual-session.spec.ts` 改用 `CODYNC_E2E_SHOTS_DIR` 环境变量）
- [x] UI 设计语言门禁与原生控件复核通过（`b12-b13-css.test.ts` 覆盖 `session-flow.css` 与 `preview-panel.css`）

---

## 三、待用户确认与独立 Auditor 复核清单
1. **待用户确认（设计/需求层面）**：
   - 多 Bot 主题色回复气泡（浅/深双主题下 `11% / 15%` 淡底 + 彩色名字与内联 `@mention`）与 `Session map` 卡片层级是否符合预期（见 `e2e-02`..`e2e-05` 截图）。
   - 紧凑批注浮窗默认尺寸（`248x116`，自适应夹紧及底边上翻）及「严格划词才弹出」交互手感是否符合预期（见 `e2e-07`、`e2e-08` 截图）。
   - 是否需要另开独立任务实现「外链 URL 元数据抓取/链接预览卡」与同步 iOS/Android/TUI 的 Bot 气泡染色及 Session Map。
   - **跨端范围决策（已由用户确认）**：用户明确决定本次仅做桌面端，手机端不做（`iOS` / `Android` 及 `TUI` 豁免不同步）。
   - **版本号决策（已由用户确认，保持 `2.64.0` 不变）**：经 `python3 tools/bump-version.py check` 核实，当前 6 处版本配置（`apps/project.yml`、`apps/Codync.xcodeproj/project.pbxproj`、`host/Cargo.toml`、`host/Cargo.lock`、`apps/desktop/package.json`、`apps/desktop/package-lock.json`）均一致为 `2.64.0`（与最新 tag `v2.64.0` 一致）。用户已明确决定**本次版本号保持 `2.64.0` 不变，不执行 bump 到 `2.65.0`**，因此本分支及本次本地合并均未修改版本号。
   - **合并与推送边界**：已完成用户授权的本地整合合并至 `integration/doc-workbench-visual-session`，**未执行 `git push`**，未替换 `/Applications/Codync.app`，未改动 `~/.codync/codync.db`，未触碰 `19222` 端口或被脏检出占用的 `refs/heads/main`。
2. **待独立 Auditor 复核**：
   - 独立核查本工作树分支提交 diff（`5648b220d..HEAD`）、`test-evidence.md` 实测命令/退出码与已知预存环境/基线测试差异（详见 `test-evidence.md`）。
   - 核查 `pre-commit` 与 CI 在远端 runner（非 `/private/tmp` 沙盒、非 Agent 登录态环境变量注入下）重跑全量 Rust 测试及三端/桌面端全量 Playwright 套件。

---

## 四、本地合并与合并后实测记录（实跑于 `integration/doc-workbench-visual-session`）

- **日期与环境**：`2026-12-17`、`node v26.8.1`、`rustc 1.99.0 (b940084d7 2026-09-28)`、`CARGO_TARGET_DIR=/tmp/codync-target-doc-visual-20261217`、`ulimit -n 4096`、`node tools/temp-home.mjs`
- **合并链与工作树核查**：
  - 远端核查：`git ls-remote origin refs/heads/main` 确认 `origin/main` 仍为 `5648b220d3253f04452781857a44a83a41fa8fa1`；`git merge-base --is-ancestor origin/main feat/doc-workbench-visual-session` 为真，`feat/doc-workbench-visual-session..origin/main` 提交数为 `0`。
  - 脏检出占用核查：`refs/heads/main`（`d0d40c6058615e38925eb2a49464747695f05eb1`）仍被外部脏主检出 `wave23-verify-20261203/repo` 占用（`git worktree add ... main` 被 Git 拒绝）；本次未触碰该脏检出，未修改 `refs/heads/main`。
  - 隔离快进合并：基于 `origin/main` 在 `/tmp/codync-wt-integration-doc-visual` 创建 `integration/doc-workbench-visual-session`，执行 `git merge --ff-only d9304282211698356f17dddd9d3f10a580f105b8`，快进后 `HEAD` 严格等于 `d9304282211698356f17dddd9d3f10a580f105b8`（线性无 merge commit，`git status --short` 干净）。
- **范围与版本核查**：
  - 版本保持 `2.64.0`：`python3 tools/bump-version.py check` 输出 `2.64.0`（`EXIT=0`）；`git diff --stat origin/main..HEAD -- apps/project.yml apps/Codync.xcodeproj/project.pbxproj host/Cargo.toml host/Cargo.lock apps/desktop/package.json apps/desktop/package-lock.json` 为空（`EXIT=0`）。
  - 不做移动端：`git diff --stat origin/main..HEAD -- apps/ios apps/android host/src/tui ':(exclude)apps/ios/Kit/Sources/CodyncKit/Resources/Languages/*.json'` 为空（`EXIT=0`，仅 `Languages/*.json` 10 份多语言文件含精确增补键）。
- **合并后全套实测结果**（完整日志存放在 Bot 工作区 `logs/integration-doc-visual-20261217/`，详细汇总见 `reports/integration-doc-visual-20261217.md`）：
  - Desktop（工作目录 `/tmp/codync-wt-integration-doc-visual/apps/desktop`）：
    - `npm ci --offline`：`EXIT=0`（added 503 packages in 4s，`01-desktop-npm-ci.log`）
    - `npm run typecheck`：`EXIT=0`（`tsc --noEmit -p tsconfig.json`，`02-desktop-typecheck.log`）
    - `npm run lint`：`EXIT=0`（`eslint .`，`03-desktop-lint.log`）
    - `npm test`：`EXIT=0`（**1509 passed / 1509 total**，0 failed，0 cancelled，0 skipped，6 suites，耗时 `35188.00ms`，`04-desktop-test.log`）
    - `npm run build`：`EXIT=0`（`out/main/index.js` 3,523.21 kB、`out/preload/index.js` 13.87 kB、`out/renderer/assets/index-fRUir0Zz.js` 8,081.01 kB，`05-desktop-build.log`）
  - Host（工作目录 `/tmp/codync-wt-integration-doc-visual`）：
    - `(cd host && cargo fmt --all --check)`：`EXIT=0`（`06-host-fmt.log`）
    - `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --bin codync-host -- hub::`：`EXIT=0`（**37 passed**，0 failed，0 ignored，2534 filtered out，耗时 `0.57s`，`07-host-test-hub.log`）
    - `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --bin codync-host -- api::`：`EXIT=0`（**98 passed**，0 failed，0 ignored，2473 filtered out，耗时 `2.95s`，`08-host-test-api.log`）
    - `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --bin codync-host -- chat::`：`EXIT=0`（**712 passed**，0 failed，0 ignored，1859 filtered out，耗时 `47.25s`，`09-host-test-chat.log`）
  - 仓库规范检查：
    - `node tools/repo-lint.mjs`（全仓库基线）：`EXIT=1`（命中项均位于本分支未改动的既有文件，本分支 `origin/main..HEAD` 改动文件 0 命中，`13-repo-lint.log`）；本记录提交通过 `.githooks/pre-commit`（`repo-lint --staged`）与 `.githooks/commit-msg` 校验。
