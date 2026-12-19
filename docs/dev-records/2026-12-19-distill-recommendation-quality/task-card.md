# Task Card: `fix/workflow-skill-recommendation-quality`

- **日期**: 2026-12-19
- **Worktree**: `/private/tmp/codync-wt-workflow-skill-quality-20261219`
- **分支**: `fix/workflow-skill-recommendation-quality`
- **基线**: `78e92d3b09f4500345eb9d92f9f1a74c0a1c4a45`（本 fork `main`）
- **性质**: fork 内部修复，不要求可提上游 PR
- **版本**: 未 bump（不 push / 不建 PR / 不打包；待验收后由合并方按发布流程处理）
- **记录原则**: 仓库内仅保留脱敏路径、命令、退出码与计数摘要；原始日志在隔离目录 `/private/tmp/codync-distill-quality-evidence-20261219/`。

## Goal

修复桌面端 Workflow / Skill 推荐质量（`host/src/distill/`），四项：

1. **拒绝即沉默**：用户拒绝某个 Skill 建议或 Workflow 草稿后，同类工作再次成功也不再生成新推荐；用户主动要求时可以重新开启。
2. **重复且成功才推荐**：只有同类工作已经成功过至少两次才进入待确认；单次任务（无论多少步骤、是否有返工）不推荐。推荐频率下降是预期行为。
3. **Skill 正文质量**：正文给出使用时机、准备、步骤、注意（失败尝试）、检查（完成标准）；description 取自任务本身，不再用固定模板句。
4. **Workflow 草稿重建**：触发 →（涉及对外影响时）1 个审批 → 1 个按原任务指令执行的 agent 步骤 → 通知。保留现有 `WorkflowDraft` 数据结构与桌面端展示不变。

## Constraints & Safety

- 仅在隔离 worktree / 分支施工；不改 App、数据库、用户已有的 Skill 与 Workflow、生产配置。
- 不 push、不建 PR、不合并、不打包、不换包。
- 临时审计 worktree 与探针测试不进入任务分支。
- 记录脱敏：不含个人绝对路径、Agent / Bot UUID。

## Acceptance Criteria

1. 四项行为落地；每项至少一个修复前失败、修复后通过的用例；已成立的三项（批准前不写盘、已有同名条目走更新、失败任务不沉淀）补回归测试。
2. `cargo fmt --check` 通过；改动文件 clippy 0 新告警；`distill::` 与 host 单测通过（命令与退出码见 `test-evidence.md`）。
3. Handoff 写明修复前后的推荐门槛与“重新开启”的交互。
4. 仅作待验收交付：不合并、不推送、不打包。
