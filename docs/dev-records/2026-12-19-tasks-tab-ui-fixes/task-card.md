# Task Card: `fix/tasks-tab-preview-links-ui`

- **日期**: 2026-12-19
- **Worktree**: `/private/tmp/codync-wt-tasks-ui-fixes-20261219`
- **分支**: `fix/tasks-tab-preview-links-ui`
- **回滚基线**: `00a5e864d8599812698de0fea10edde336f79d6a`
- **版本**: 保持 `2.64.3`（Host 与 Desktop 均未变更）
- **记录原则**: 仓库内仅保留脱敏路径与命令/退出码/计数摘要；原始日志与截图保存在隔离日志目录 `<isolated-logs>/20261219-tasks-tab-ui-fixes/`。

## Goal

1. **任务 tab（原会话视图）**：统一命名为 Tasks / 任务，群聊分段 `Overview | Tasks`；任务 tab 顶层不再展示产物/文档上下文或扫描工作区文件；产物仅在具体任务详情（展开）与该任务的 thread tab 内展示；状态统计与筛选计数对称（Active / Needs you / Failed / Stopped / Done 之和等于总任务数）；上下文百分比使用语义标签 `Context N%` / `上下文 N%` 并带 `contextLine` tooltip，移除多余工作区胶囊；例行任务默认折叠为 `Routine (N)`；视觉层级收敛为轻量克制。
2. **资料库 / Preview 去污染**：Host `workspace.rs list_files` 跳过嵌套仓库目录（含 `.git` 的子目录，根目录不跳过）、降级仓库元文档、先收集再按 mtime/根目录优先排序后截断并限制遍历上限；Preview 优先展示与当前会话相关文件（已打开文档、校验文件、聊天附件/产物），工作区文件折叠为次要区；移除无目标时盲开第一个文件的逻辑；Library 保持完整产物/共享文件/附件浏览器。
3. **浏览器隔离**：按端元数据自动判定（非本地/云端节点 Bot 直接使用隔离浏览器，本地 Bot 仅本地预览），不提供切换/偏好开关/解释文案；前端在 `browserOpen`/`browserResize` 请求前将 viewport 宽高钳位到 Host 允许范围（宽 320..=1280，高 240..=800），修复 `viewport 'height' must be between 240 and 800`；后端能力保持不变。
4. **可视会话与 Markdown**：普通文本裸 `https?://` 自动链接并保留中文标点与全角括号边界，不影响现有 Markdown 链接、行内代码与围栏代码；`.md-link` 在浅色主题可读、保留下划线且不用霓虹色；`InlineAppFrame` 展开按钮移出 iframe 覆盖层到独立安全条；基于当前可见团队/会话 Bot 名单动态渲染普通文本 Bot 徽章（无需 `@`、不写死名字、避开行内代码/围栏代码/URL/Markdown 链接、带 `@` 不重复、短/常见名谨慎整词与最长优先匹配），补齐中英文名、标点相邻、代码块不误伤单测。

## Constraints & Safety

- 严格隔离：仅在该 worktree 施工；严禁触碰其他 checkout、PR #1274、`/Applications/Codync.app`、主 checkout、线上 App/DB/配置。
- 严禁 `git push`、合并本地 main/dev、创建或修改 PR、打包/换包、升级 DB Schema（保持 `SCHEMA=18`）。
- 阶段留痕；遇额度耗尽或超时立即回报精确错误与 profile，不擅自切换执行端。
- 设计门禁：fill + border 不混用、不用违规绿/蓝/紫 chrome、`.md-link` 可读+下划线+非霓虹、不用 uppercase+tracking、4px 网格、10 语种 i18n 同步。
- 交互红线：普通点击不弹批注框，仅真实划词选中弹浮条；图片点击进应用内预览并可返回。
- 验收前不得合并/push/打包。

## Acceptance Criteria

1. 四项均落地且有单测/构建覆盖：云端 vs 本地端分支与 height > 800 钳位；动态 Bot 名单纯文本徽章避开 code/URL/link；任务 tab 无顶层产物、具体任务详情与任务 tab 有产物。
2. 提交前完成改动范围 lint / typecheck / 单元测试；适用则跑 Playwright/E2E，或写明缺依赖原因。
3. Host 定向测试 + `cargo fmt --check` + `cargo clippy` 改动文件 0 新告警；Desktop `typecheck` / `lint` / `build` / 受影响单测；Playwright 浅/深、宽/窄实拍（若可运行）。
4. 仅作待验收交付，不合并、不推送、不打包，交由独立验收复验。
