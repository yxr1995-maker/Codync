# 发布与合并前检查清单（Release Checklist）

- **目标分支**：`feat/doc-workbench-visual-session`（待评审合并回 `dev`，当前不合并 `main`、不执行 `git push`）
- **基线提交**：`5648b220d3253f04452781857a44a83a41fa8fa1`

---

## 一、跨端范围与平台影响边界
- **本次实际覆盖并验证的端**：
  - **Rust Host (`host/`)**：图片工作区/附件预览支持（`api::workspace`、`api::bots`）与群聊活跃态外部状态一致性修复（`chat::group::chats`、`chat::work::tasks`、`hub`）。
  - **Desktop (`apps/desktop/`)**：Doc Workbench 5 项能力、统一可视化会话面板（`Session map`）、按 Bot 主题色回复气泡与 `@mention`、图片点击内嵌预览与滚动恢复、严格划词触发紧凑批注浮窗、成员活跃状态同步。
- **未改动/待跨端评估的范围（遵循 `AGENTS.md` 跨端约定，已在本清单透明列出）**：
  - **iOS (`apps/ios/`)、Android (`apps/android/`)、Terminal UI (`host/src/tui/`)**：本次聚焦桌面端 Doc Workbench + Visual Session MVP 收口与桌面端/Host 状态修复；上述三端本次未引入改动也未本地构建/真机跑测。后续若需跨端同步「按 Bot 回复着色气泡 / Session map / 富链接预览卡」，需在对应 PR 补齐三端实现与 Maestro/TUI 验收。
  - **网站截图 (`web/`)**：待桌面端 UI 与交互经用户评审定型后，再统一更新官网截图与演示组件（`web/public/screens/`、`web/app/components/`）。
  - **链接预览卡（外链 OG/Twitter 摘要抓取）**：当前仓库尚无外链抓取能力（见 `dev-log.md`），需待安全/隐私策略（SSRF 防护、域名开关）与四端 UX 定案后另开需求落地，本次不包含未审计的外链爬虫。
  - **多语言文件 (`apps/ios/Kit/Sources/CodyncKit/Resources/Languages/*.json`)**：经 `git diff --numstat 5648b220d..HEAD` 确认仅包含 `dcb0aec5e` 与 `01ffba8c8` 精确新增键（10 门语言每份 `+125 / -1`），无整文件重排噪音；新增批注按钮文案 `Copy` 等已复用现有词典键。

---

## 二、合并前前置门禁
- [x] Desktop：`npm run typecheck`、`npm run lint`、`npm test`、`npm run build` 全通
- [x] Desktop E2E（隔离无头沙盒）：`doc-workbench-visual-session.spec.ts` 5/5 全通，且 `e2e-01`..`e2e-08` 8 张视觉证据截图全部经人工识图核查
- [x] Host：`cargo fmt --all --check`、`cargo build`、改动所涉模块 `chat::` / `api::` / `hub::` 全通
- [x] 仓库规范：本地改动文件的 `repo-lint` 与 `Languages/` diff 清洁校验通过
- [x] 未触碰禁用红线（未改 `/Users/earan/Codync-builds/wave23-verify-20261203/repo`、未合入 `main`、未 `git push`、未覆盖 `/Applications/Codync.app`、未写生产 `~/.codync/codync.db`）

---

## 三、待用户确认与独立 Auditor 复核清单
1. **待用户确认（设计/需求层面）**：
   - 多 Bot 主题色回复气泡（浅/深双主题下 `11% / 15%` 淡底 + 彩色名字与内联 `@mention`）与 `Session map` 卡片层级是否符合预期（见 `e2e-02`..`e2e-05` 截图）。
   - 紧凑批注浮窗默认尺寸（`248x116`，自适应夹紧及底边上翻）及「严格划词才弹出」交互手感是否符合预期（见 `e2e-07`、`e2e-08` 截图）。
   - 是否需要另开独立任务实现「外链 URL 元数据抓取/链接预览卡」与同步 iOS/Android/TUI 的 Bot 气泡染色及 Session Map。
   - **版本号约定**：按 `AGENTS.md`，发布前合并进 `main` 需对涉及 `apps/` / `host/` 的源码改动递增 `MARKETING_VERSION`（当前分支尚未递增版本号，待合并 `dev` / 发版决策时统一处理）。
2. **待独立 Auditor 复核**：
   - 独立核查本工作树分支提交 diff（`5648b220d..HEAD`）、`test-evidence.md` 实测命令/退出码与已知预存环境/基线测试差异（详见 `test-evidence.md`）。
   - 核查 `pre-commit` 与 CI 在远端 runner（非 `/private/tmp` 沙盒、非 Agent 登录态环境变量注入下）重跑全量 Rust 测试及三端/桌面端全量 Playwright 套件。
