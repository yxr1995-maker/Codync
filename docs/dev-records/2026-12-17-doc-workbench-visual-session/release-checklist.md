# 发布与合并前检查清单（Release Checklist）

- **目标分支**：`feat/doc-workbench-visual-session`（对齐基线 `origin/main`，待用户审阅确认后向目标分支 `main` 合入，当前本地不合并 `main`/`dev`、不执行 `git push`）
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
   - **版本号决策（已由用户确认，保持 `2.64.0` 不变）**：经 `python3 tools/bump-version.py check` 核实，当前 6 处版本配置（`apps/project.yml`、`apps/Codync.xcodeproj/project.pbxproj`、`host/Cargo.toml`、`host/Cargo.lock`、`apps/desktop/package.json`、`apps/desktop/package-lock.json`）均一致为 `2.64.0`（与最新 tag `v2.64.0` 一致）。用户已明确决定**本次版本号保持 `2.64.0` 不变，不执行 bump 到 `2.65.0`**，因此本分支及后续待授权合并阶段均不修改版本号。
   - **待命与合并边界**：当前分支保持本地待命，**未经用户明确指令不得执行合并到 `main` 或 `git push`**。
2. **待独立 Auditor 复核**：
   - 独立核查本工作树分支提交 diff（`5648b220d..HEAD`）、`test-evidence.md` 实测命令/退出码与已知预存环境/基线测试差异（详见 `test-evidence.md`）。
   - 核查 `pre-commit` 与 CI 在远端 runner（非 `/private/tmp` 沙盒、非 Agent 登录态环境变量注入下）重跑全量 Rust 测试及三端/桌面端全量 Playwright 套件。
