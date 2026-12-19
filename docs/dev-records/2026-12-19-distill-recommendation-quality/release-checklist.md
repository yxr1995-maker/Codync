# 发版与合入检查清单: `fix/workflow-skill-recommendation-quality`

- **日期**: 2026-12-19
- **分支 / Worktree**: `fix/workflow-skill-recommendation-quality`（`/private/tmp/codync-wt-workflow-skill-quality-20261219`）
- **基线**: `78e92d3b09f4500345eb9d92f9f1a74c0a1c4a45`（本 fork `main`，未推送）
- **性质**: fork 内部修复，不要求可提上游 PR

## 1. 版本号与安全红线

- [x] 版本保持 `2.64.3`（`host/Cargo.toml`、`apps/desktop/package.json` 未改）。合并方按仓库规则在进入 `main` 前补 patch bump。
- [x] 未合并、未 push、未建 PR、未打包、未替换应用、未触碰生产配置。
- [x] 未改 App 源（`apps/` 零改动）；未改用户已有 Skill / Workflow 的文件或启用状态。
- [x] 无 DB schema 变更：拒绝标记写入既有 `kv` 的 `distill:patterns` JSON；旧记录缺 `dismissed` 字段时按默认值加载（`serde(default)`），旧宿主读到新字段会忽略，可回滚。
- [x] 仓库 diff 与开发记录已扫描个人主目录路径、Bot UUID、邮箱与密钥：0 命中。
- [x] 额外行为变更（超出四项范围，需主 bot / 验收确认）：`distillApproveWorkflowDraft` 省略 `enable` 时默认由 `true` 改为 `false`。桌面端一直显式传 `false`，不受影响；其他调用方需显式传 `true` 才会启用草稿。

## 2. 推荐门槛（修复前后）

| | 修复前 | 修复后 |
| --- | --- | --- |
| 触发条件 | `TriggerPolicy` 默认 `minToolSteps=4`、`minSubstantiveSteps=2`、`minReworkSteps=1`；`MultiStepToolExecution` 或 `ReworkRecovery` 任一满足即推荐，**单次任务即可生成待确认项** | 任务必须 `done`、至少一个“做过事”的步骤（纯读取 / 搜索 / 思考不算），且同一模式（标题 + 摘要词元，不含工具名）已在**至少 2 个不同 taskId** 上成功；`minRepeatCount` 强制下限 2 |
| 触发原因 | `multiStepToolExecution` / `reworkRecovery` / `repeatedPattern` 三选一 | 只产出 `repeatedPattern`；旧变体仅用于读取历史记录 |
| 频率 | 单个复杂任务就推荐 | 同类工作第二次成功后才推荐；频率下降是预期行为 |

补充：`triggerPolicy` 的三个旧字段（`minToolSteps` / `minSubstantiveSteps` / `minReworkSteps`）仍被接受以便旧调用方加载，但不再参与判断；`minRepeatCount` 强制下限为 2，调用方不能把门槛降到单次任务。

## 3. “拒绝后重新开启”的出口

- 用户拒绝（`distillDismissSkillProposal` / `distillDismissWorkflowDraft`，含 `delete: true`）后，宿主在模式索引记下 `dismissed.skill` / `dismissed.workflow`，同类工作再次成功也不再生成对应待确认项；Skill 与 Workflow 分别记录，互不影响。
- 重新开启：调用 `distillTrajectory` 时带 `force: true`。宿主清除该模式的拒绝记录，并立即为当前轨迹生成新的待确认项；此后同类工作照常推荐。入口是宿主 RPC（本分支不改 App，桌面端暂未加按钮，见未决项）。
- 计数不清零：拒绝只记“不要”，不重置成功次数；重开后下一次成功仍按既有次数判断。

## 4. 跨端与文档影响

- **Desktop**（`apps/desktop`）：不消费新字段，也不需要改。`apps/desktop/src/shared/distill.ts` 已含 `repeatedPattern`；`bot-store.ts` 的 `approveWorkflowDraft` 一直显式传 `enable: false`；`skipReason` 未被桌面端解析，新增的 `dismissed` 不影响展示。
- **iOS / Android / TUI**：`grep -rln distill apps/ios apps/android host/src/tui` 无结果，不消费该链路，不受影响。
- **Website（`web/`）**：该推荐链路是 fork 宿主内部功能，站点与用户手册无对应页面，无需同步。
- **文档**：本目录四件套（`task-card.md`、`dev-log.md`、`test-evidence.md`、`release-checklist.md`）。

## 5. 合并前门禁

- [x] `cd host && cargo fmt --check` → exit 0。
- [x] `cd host && cargo test --bin codync-host distill` → 34 passed，exit 0。
- [x] 改动文件 clippy 0 诊断；仓库级 `-D warnings` 的既有红项与本次无关（详见 `test-evidence.md`）。
- [ ] 待独立验收官复验 PASS。
- [ ] 待用户 / 主 bot 明确授权后才可 push、建 PR、合并或打包。
- [ ] 合并方补 patch 版本 bump。

## 6. 回滚点

- 本分支在基线上只有一个修复提交；回滚：`git reset --hard 78e92d3b09f4500345eb9d92f9f1a74c0a1c4a45`（或 `git revert <commit>`）。
- 数据无需迁移回滚：旧宿主忽略 `dismissed` 字段；新宿主把缺失字段读为“未拒绝”。已生成的待确认项可照常在界面删除。
- 已知回滚副作用：修复前生成的旧待确认项指纹含工具名，升级后同一工作可能再生成一条新待确认项；属于一次性历史兼容，不影响新逻辑。

## 7. 未决项

- 桌面端尚无“重新推荐”按钮（需改 App，超出本任务“不改 App”约束）。
- 模式索引上限 500 条，最早的拒绝记录可能被淘汰后重新出现；上限是既有设计，本次未改。
- 旧版本宿主生成的待确认项与新指纹不互通（见回滚副作用）；如需清理，合并后可另行做一次历史记录整理。

## 8. 计数缺陷修复后的增量（`041dcc8b8`）

- [x] 提交前在固定工具链 `1.99.0`（`host/rust-toolchain.toml`）上复核：`cd host && cargo fmt --check` → 退出码 0；`cargo test --bin codync-host distill::quality_tests` → 30 passed，退出码 0；`cargo test --bin codync-host distill` → 39 passed，退出码 0。详细命令与日志见 `test-evidence.md` 第 7.1 节。
- [ ] **clippy 门禁未满足**：`cd host && cargo clippy --bin codync-host -- -D warnings` 在固定工具链上退出码 101，35 条诊断全部位于本分支未改动的 18 个文件（内容与基线 `78e92d3b0` 逐个相同），`host/src/distill/` 下 0 条。原因是基线既有问题，不是本次改动引入；是否处理由合并方决定。文件清单与依据见 `test-evidence.md` 的“clippy 门禁未满足”。
- [x] 未改 App 源、DB schema、生产配置、用户已有 Skill / Workflow；未清理 200 条待确认 Skill 提案和 200 条 Workflow 草稿，数据原样保留。
- [x] 未加 UI 的 force re-open 按钮：重新开启仍只有宿主 RPC `distillTrajectory` 的 `force: true` 入口。
- [x] 未 push、未建 PR、未合并、未打包、未换包。
- [ ] 待独立验收官复验这次缺陷修复（本轮仅按验收反馈修正）。
- [ ] 用户 / 主 bot 授权后，合并方需补 patch 版本 bump。
- [ ] PostHog：宿主事件枚举与事件参考文档中没有 distill 事件，`observe` 里也没有 `distillTrajectory` 的映射，本机无 PostHog 凭据；按本任务范围未新增事件、未建 *Bug fixes* 看板洞察。合并方按 `docs/features/analytics.md` 的 bug 修复要求补齐。

## 9. 回滚点（当前）

- 计数修复已提交在 `041dcc8b8` 之上（提交号以分支 `git log` 为准）。只撤销计数修复：`git revert <该提交>`，或在本分支上 `git reset --hard 041dcc8b8cbfbc2a7ffda4e1a3ede47e537fc124`（会丢弃工作区未提交的改动）。
- 若连前一次修复一起回滚，回到 `78e92d3b09f4500345eb9d92f9f1a74c0a1c4a45`（见第 6 节）。
- 计数修复不改存储结构：`prior_success_count` 只读；失败 / 只读任务不再写入 `distill:patterns`，旧宿主读到多一条任务 ID 也照常加载。
