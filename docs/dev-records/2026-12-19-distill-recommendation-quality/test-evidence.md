# 测试证据汇总: `fix/workflow-skill-recommendation-quality`

- **日期**: 2026-12-19
- **Worktree**: `/private/tmp/codync-wt-workflow-skill-quality-20261219`
- **分支**: `fix/workflow-skill-recommendation-quality`
- **回滚基线**: `78e92d3b09f4500345eb9d92f9f1a74c0a1c4a45`（本 fork `main`）
- **原始日志**: `/private/tmp/codync-distill-quality-evidence-20261219/`（仓库外，不提交；下列结论均可在对应日志中复核）
- **工具链**: macOS，`rustc 1.97.1`，`cargo 1.97.1`（Homebrew）。仓库 `rust-version` 为 1.91；本机 clippy 比 CI 固定工具链新，仓库内既有诊断因此偏多，均与本分支改动文件无关。

## 1. 修复前失败（红）

- 做法：源码取基线 `78e92d3b0`，仅加入新写的 `host/src/distill/quality_tests.rs` 后运行。
- 命令：`cd host && cargo test --bin codync-host distill::quality_tests`
- 结果：**FAILED. 8 passed; 16 failed; 0 ignored**，退出码 **101**（日志 `01-before-fix-quality_tests.log`）。

按修复项归类的红用例（名称均在上面的失败清单中）：

| 修复项 | 修复前失败的用例 |
| --- | --- |
| 单次任务不推荐 | `a_single_completed_task_recommends_nothing`、`an_elaborate_first_task_recommends_nothing`、`work_repeated_but_once_failed_is_not_recommended`、`counting_the_same_task_twice_is_not_repetition` |
| 拒绝后不再推荐 | `a_dismissed_suggestion_does_not_come_back_for_the_same_work`、`a_dismissed_draft_does_not_come_back_and_leaves_the_skill_alone`、`dismissed_work_can_be_offered_again_when_the_user_asks` |
| Skill 正文 / description 质量 | `the_description_names_when_to_use_the_skill_from_the_task`、`the_instructions_give_what_it_needs_the_steps_and_how_to_check_the_result`、`a_chinese_task_is_written_up_in_chinese`、`a_failed_attempt_becomes_a_warning_and_not_a_step` |
| Workflow 草稿重建 | `a_draft_runs_the_task_as_asked_and_does_not_replay_tool_calls`、`a_draft_of_work_that_reaches_outside_asks_before_it_runs`、`saving_a_draft_without_saying_so_leaves_it_disabled` |

另有两个用例在修复前失败，原因是它们的构造需要“两次成功任务”才成立，而非旧行为本身：`a_third_run_adds_no_second_proposal`、`an_existing_skill_for_the_same_work_is_updated_not_duplicated`。`failed_or_stopped_work_leaves_nothing_behind`、`a_proposal_writes_nothing_until_it_is_approved` 等既有契约用例在修复前已通过，作为回归保护保留。

**指纹用例的红记录说明**：`the_same_work_with_different_tools_is_still_the_same_work` 是修复过程中为“指纹不含工具”补的回归用例；旧代码对单次任务也会触发，因此它在修复前不能干净地失败，没有单独的红记录，只作为修复后的回归保护。

## 2. 修复后通过（绿）

- 命令：`cd host && cargo test --bin codync-host distill`
- 结果：**ok. 34 passed; 0 failed; 0 ignored**，退出码 **0**（日志 `12-final-distill-and-rpc-tests.log`；本轮在最终工作树上重跑结果相同）。
- 覆盖范围：`distill::quality_tests`（25）、`distill::tests`（7）、`api::distill::tests`（2）。含“重复且成功才进入待确认、批准前不写盘”“已有同名条目走更新”“失败 / 停止 / 运行中不沉淀”。
- 命令：`cd host && cargo fmt --check` → 退出码 **0**（本轮重跑）。

## 3. 静态检查

- `cd host && cargo clippy --bin codync-host -- -D warnings` → 退出码 **101**；对输出执行 `grep -i distill` 为 **0 条**。全部诊断位于本分支未触碰的既有文件（`src/plugins/`、`src/network/`、`src/agent/` 等）。
- `cd host && cargo clippy --all-targets -- -D warnings` → 退出码 **101**；除上述既有诊断外，还包含 4 个未触碰的集成测试目标的既有 lint 诊断（`tests/turns_e2e.rs`、`tests/mcp_tasks_e2e.rs`、`tests/group_workspace_proxy_e2e.rs`、`tests/plugins_e2e.rs`，日志 `08-clippy.log`、`10-clippy-after-fixes.log`、`14-clippy-final.log`）。改动文件 `host/src/distill/*` 与 `host/src/api/distill.rs` 无诊断。
- 结论：改动文件 clippy 0 新告警；仓库级 `-D warnings` 在本机工具链上因既有诊断整体为红，与本分支无关。

## 4. 全量 Host 单测（参考）

- 命令：`cd host && cargo test --bin codync-host`
- 结果：**FAILED. 2654 passed; 3 failed; 2 ignored**，退出码 **101**（日志 `11-full-host-tests.log`）。
- 3 个失败均为环境相关、位于本分支未触碰的模块：
  - `service::tests::tests_run_in_a_temporary_home`：直接运行触发“必须经 `tools/temp-home.mjs` 运行”的保护；在临时 HOME 下该用例通过（日志 `13-three-env-failures-under-temp-home.log`）。
  - `agent::login_profiles::account::tests::a_registry_token_stays_signed_in_with_a_new_agy_on_path`：本机 agy 登录登记状态相关。
  - `sandbox::tests::an_agent_doesnt_start_in_a_temporary_folder_or_one_it_writes_reached_through_a_link`：worktree 位于 `/private/tmp` 下，命中“临时目录”保护。
- 无 `distill` 或 `api::distill` 用例失败。

## 5. 未运行项

- **Desktop / iOS / Android / TUI 构建与测试**：未运行。本分支不改任何 App 源；宿主返回的 `SkillProposal` / `WorkflowDraft` 字段与旧值保持兼容（`TriggerReason` 旧变体保留，桌面端 `apps/desktop/src/shared/distill.ts` 已能读取 `repeatedPattern`，且桌面端一直显式传 `enable: false`）。`apps/desktop` 的 `npm run typecheck / lint / test` 不适用于零 App 改动。
- **E2E（Playwright / Maestro）**：未运行。这是宿主内部推荐门槛与草稿生成逻辑，无界面改动；任务约束禁止打包、换包与 push，隔离沙箱 E2E 需要另行构建宿主与桌面端，超出本次“最小修复”的验证面。推荐链路的端到端行为已由 `api::distill::tests`（RPC 权限、提取、审批、拒绝）覆盖。
- **版本 bump / 打包 / 推送 / PR / 合并**：按任务约束未运行；合并方需按仓库发布规则补 patch bump。

## 6. 脱敏

- 本记录与 `dev-log.md` 仅含仓库相对路径、命令、退出码与计数；不含个人主目录路径、Bot UUID、密钥或邮件地址。
- 原始日志留在仓库外；其中环境失败行可能含本机绝对路径，不进入提交。
