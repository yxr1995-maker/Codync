# 测试证据与验证范围说明: `v2.64.3` 四线统一整合

- **已验证代码基线（Code HEAD）**：`645b804d6c4b1ff47df593be0ad7fd97cd06a611`（`fix(bot): return cleanly from fallback when Step 0 reconfigures`）；最终交付提交仅补充本目录纯文档记录，相对 `645b804d6` 零代码变更。
- **完整详尽报告与原始日志**：保存在隔离工作区 `<bot-workspace>/reports/fork-merge-v2643-report.md` 及 `<bot-workspace>/logs/fork-merge-v2643-20261218/`。

## 1. 最终 Code HEAD (`645b804d6`) 实跑门禁汇总

| 检查项 | 执行命令 / 环境 | 退出码 | 精确计数与结果 | 原始日志 |
|---|---|---|---|---|
| 版本校验 | `python3 tools/bump-version.py check` | `0` | 输出 `2.64.3` | `<bot-workspace>/logs/fork-merge-v2643-20261218/01-bump-version-post.log` |
| `repo-lint` 基线 vs 增量核验 | `node tools/repo-lint.mjs` + 基线 `5648b220d` 比对 | `1`（全为基线） | 全库 17 条命中（分布于 `cdp.rs`、`plugins/install.rs`、`plugins/mod.rs`、`PluginWebView.kt`、`group/tests.rs` 5 个文件），5 文件相对 `5648b220d` 差异数 `0`；**本分支新增及修改文件 0 违规** | `<bot-workspace>/logs/fork-merge-v2643-20261218/02-repo-lint-post.log` |
| `git diff --check` 空白核验 | `git diff --check 5648b220d..HEAD` 与 `git diff --check 34daa9c40..HEAD -- ':!apps/desktop/src/renderer/public/vendor/pdfjs/standard_fonts/LICENSE_LIBERATION'` | `0` | `LICENSE_LIBERATION` 来自 Fork 基线 `5648b220d`（blob SHA `aba73e8a403084a93a245ca00e4a0db007886e0a` 零改动），豁免第三方许可文件本身尾空格后全量 **0 告警** | `<bot-workspace>/logs/fork-merge-v2643-20261218/02-repo-lint-post.log` |
| Desktop 静态与单测 | `npm run typecheck && npm run lint && npm test && npm run build` | 全 `0` | `typecheck`: 0；`lint`: 0；`npm test`: **1526 passed, 0 failed, 0 skipped**（6 suites）；`build`: 0 | `<bot-workspace>/logs/fork-merge-v2643-20261218/03-desktop-core-post.log` |
| Desktop 7 项定向 Playwright E2E | 独立端口 + 临时 `HOME` 沙盒（英文 `AppleLanguages`，`CODYNC_HOST_BIN` 指向 `645b804d6`），测试结束立即销毁进程与临时目录：`agent-switch-sign-in.spec.ts`、`permissions-mode.spec.ts`、`fallback-reorder.spec.ts`、`workflow-chat-approval.spec.ts`、`doc-workbench-visual-session.spec.ts`、`manual-concurrency-ui.spec.ts`、`details-panel-dock.spec.ts` | `0` | **14 passed, 0 failed**（注：默认中文 OS locale 下 3 个上游英文文案 spec 超时，沙盒配置英文 `AppleLanguages` 后全数通过） | `<bot-workspace>/logs/fork-merge-v2643-20261218/07-desktop-playwright.log` |
| Host `fmt` & `clippy` | `cargo fmt --all --check && cargo clippy --locked --bin codync-host --tests` | 全 `0` | `fmt`: 0；`clippy`: 0 errors | `<bot-workspace>/logs/fork-merge-v2643-20261218/04-host-fmt-clippy-agent-post.log` |
| `codync-agent` 测试 | 清理继承的 `GEMINI_HOME` / `CODYNC_AGENT_ACCOUNT` / `ANTIGRAVITY_APP_DATA_DIR` 后在 `temp-home` 下运行 `cargo test --locked -p codync-agent` | `0` | lib **315 passed, 0 failed, 0 ignored** + `stop_all` **1 passed, 0 failed** + doc-tests 0 | `<bot-workspace>/logs/fork-merge-v2643-20261218/04b-codync-agent-clean-post.log` |
| Host 20 个核心单元作用域 | `node ../tools/temp-home.mjs cargo test --locked --bin codync-host <scope>` | 19 个作用域 `0`；`chat::team` 单跑补测 `0` | 除 `chat::team` 外 19 个作用域共 **1,069 passed, 0 failed**；`chat::team`（167 项）整批连续运行因本机 iroh QUIC 5s 握手探测偶发 1 项 `Elapsed(())` 超时（`remote.rs:3344`），涉及用例（`parked_remote_request_*`、`cancel_while_sent_*`、`unauthorized_cancel_*`）独立单跑均在 `0.28s` `EXIT=0` 通过 | `<bot-workspace>/logs/fork-merge-v2643-20261218/05-host-unit-suites-post.log`、`05b-chat-team-exact-post.log`、`05c-chat-team-exact-post.log`、`05e-chat-team-parked-exact-post.log` |
| Host 13 组 E2E 套件 | `node ../tools/temp-home.mjs cargo test --locked --test <suite>`（13 组） | **全 `0`** | **220 passed, 0 failed, 0 ignored**：`workflows_e2e` (7/7)、`work_e2e` (101/101)、`decision_e2e` (18/18)、`team_e2e` (8/8)、`group_network_e2e` (9/9)、`manage_e2e` (4/4)、`rewind_e2e` (5/5)、`stop_late_e2e` (1/1)、`ex15_bot_request_subtasks_e2e` (5/5)、`relay_context_e2e` (4/4)、`group_watchdog_plugin_e2e` (7/7)、`fallback_e2e` (40/40)、`fallback_resend_e2e` (11/11) | `<bot-workspace>/logs/fork-merge-v2643-20261218/06-host-e2e-suites-post.log` |

## 2. iOS / Android 如实口径标注

- **iOS（完整 App & SPM `CodyncKit`）：`BLOCKED / 未获取`**
  - 本机 `xcode-select -p` 指向 `/Library/Developer/CommandLineTools`，未安装完整 Xcode（无 `Xcode.app`）。
  - `09-ios-kit-swift-test.log` 实测运行 `swift test` 时因 `/usr/bin/actool` 依赖完整 Xcode 而构建失败（`Build failed` / `fatalError`），故不仅完整 Xcode iOS App 构建/测试无法执行，连纯 SPM `CodyncKit` 包测试亦未能在本机通过，如实标记为 **`BLOCKED / 未获取`**（需在具备完整 Xcode 的 macOS CI Runner 补验）。
- **Android：`未跑完整测试（仅工具可用性检查）`**
  - `08-ios-android-check.log` 仅核查工具链存在性（`apps/android/gradlew` 脚本存在、`gradle not found`），且实测 `java -version` 返回 `Unable to locate a Java Runtime`，未运行 `./gradlew` 构建与单测/仪器测试，如实标记为 **`未跑完整测试（仅工具可用性检查）`**（需在具备 JDK/Android SDK 的 CI Runner 补验）。

## 3. 独立验收占位符

- **状态**：`待独立验收官核验`
- **待填核验项目**：
  - [ ] 核对 Code HEAD 与最终 docs HEAD 之间无代码差异（`git diff <code-head>..HEAD -- ':!docs/'` 为空）
  - [ ] 复核 `645b804d6` 修复与 `fallback_resend_e2e` 11/11 实跑日志
  - [ ] 复核 7 项 Playwright E2E（14/14）与 `repo-lint` 增量 0 违规 / `LICENSE_LIBERATION` 豁免证据
  - [ ] 确认 iOS（`BLOCKED / 未获取`）与 Android（`未跑完整测试`）已排入具备相应工具链的 CI 门禁补跑
  - **独立验收官结论**：`待填写（PASS / FAIL）`
  - **独立验收官签名 / 备注**：`待填写`
