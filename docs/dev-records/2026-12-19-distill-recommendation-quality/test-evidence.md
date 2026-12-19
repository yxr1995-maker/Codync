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

## 7. 独立验收后的计数缺陷修复

- 起点：`041dcc8b8cbfbc2a7ffda4e1a3ede47e537fc124`（工作区干净）。
- 缺陷：`distill_trajectory` 的模式计数入口只看 `Done` 和工具步骤，不要求做过实事。只读成功一次 + 实质动作成功一次时，只读任务先被写入模式索引，第二次即触发推荐。
- 先写回归测试、后改实现。修复前命令：`cd host && cargo test --bin codync-host distill::quality_tests` → **FAILED. 26 passed; 3 failed; 0 ignored**，退出码 **101**（日志 `01-before-fix-quality_tests.log`）。三条失败：只读后一次实质成功仍触发；实质成功后只读把计数从 1 加到 2；只读反复执行仍被计入。
- 实现：`host/src/distill/mod.rs` 计数入口复用 `trigger::did_something`；`host/src/distill/trigger.rs` 让只读轨迹返回未加 1 的已有成功数；`host/src/distill/store.rs` 新增只读的 `prior_success_count`，按与 `record_pattern_and_prior_count` 相同的口径排除本次 `taskId`。`host/src/distill/quality_tests.rs` 增加 5 个用例（25 → 30）。
- 过程中的探针：已计数的任务以只读形式再次上报时，`pattern_occurrences` 报 2、应为 1（`06-probe-counted-task-as-lookup.log`，退出码 101）；改为排除本次 `taskId` 后通过。
- 最终命令与结果（均在 `cd host` 下执行）：
  - `cargo test --bin codync-host distill::quality_tests` → **ok. 30 passed; 0 failed**，退出码 **0**（`08-final-quality_tests.log`）。
  - `cargo test --bin codync-host distill` → **ok. 39 passed; 0 failed**，退出码 **0**（`09-final-distill-all.log`）。
  - `cargo fmt --check` → 退出码 **0**，无输出（`05-cargo-fmt-check.log`）。
  - `cargo clippy --bin codync-host -- -D warnings` → 退出码 **101**（`07-clippy.log`）。诊断全部位于本分支未改动的既有文件；输出中 `distill` 命中 **0** 次。
- 未运行：Desktop / iOS / Android / TUI 构建与测试、Playwright / Maestro E2E、版本 bump、打包、push、PR、合并、PostHog 事件与看板（宿主事件枚举及事件参考文档中 `distill` 均为 0 命中，环境无 PostHog 凭据；本次按范围约束不新增事件种类）。
- 原始日志留在仓库外 `/private/tmp/codync-distill-count-evidence-20261219/`；未清理任何待确认 Skill 提案或 Workflow 草稿。

### 7.1 提交前复核（固定工具链）

- 工具链更正：本记录开头和第 3 节、第 7 节的 clippy 结果都出自本机默认的 Homebrew `rustc 1.97.1`。它排在 PATH 最前，会忽略 `host/rust-toolchain.toml` 固定的 `1.99.0`，不是 CI 使用的工具链。把 rustup 的代理放到 PATH 最前后，从 `host/` 运行得到的是 `rustc 1.99.0`、`clippy 0.1.99`。
- 归因更正：此前把 clippy 的红项归因于“本机 1.97.1 的新 lint”不成立。固定工具链 `1.99.0` 上同一条命令同样为红。
- 复核对象：起点 `041dcc8b8cbfbc2a7ffda4e1a3ede47e537fc124` 加上本次 7 个文件的工作区改动（+166 / −8），复核前后 `git diff` 的 sha256 一致。
- 固定工具链下的命令与结果（均在 `cd host` 下执行，日志在仓库外 `/private/tmp/codync-distill-count-recheck-20261219/`）：

  | 命令 | 结果 | 退出码 | 日志 |
  | --- | --- | --- | --- |
  | `cargo fmt --check` | 通过，无输出 | **0** | `p1-fmt.log` |
  | `cargo test --bin codync-host distill::quality_tests` | **ok. 30 passed; 0 failed; 0 ignored** | **0** | `p4-quality_tests.log` |
  | `cargo test --bin codync-host distill` | **ok. 39 passed; 0 failed; 0 ignored** | **0** | `p5-distill.log` |
  | `cargo clippy --bin codync-host -- -D warnings` | **失败**，35 条诊断，`distill` 命中 0 次 | **101** | `p2-clippy-bin.log` |

- 默认工具链（Homebrew 1.97.1）下的对照：`cargo fmt --check` 退出码 0；`distill::quality_tests` 30 passed，退出码 0（`h2-quality_tests.log`）；`distill` 39 passed，退出码 0（`h3-distill.log`）；`cargo clippy --bin codync-host -- -D warnings` 退出码 101，39 条诊断，`distill` 命中 0 次（`h4-clippy-bin.log`）。
- CI 使用的 `cargo clippy --workspace --all-targets -- -D warnings` 在固定工具链上同样为红（退出码 101，`p3-clippy-ci.log`），它在第一个出错的目标 `tests/group_workspace_proxy_e2e.rs` 处就停下，没有完整跑完，其条数不作依据。

#### clippy 门禁未满足

- **状态：未满足。** `cargo clippy --bin codync-host -- -D warnings` 在固定工具链上退出码 101。
- **原因在基线，不在本次改动。** 35 条诊断分布在 18 个文件里，逐个核对过：这 18 个文件在本分支上的内容与基线 `78e92d3b0` 的 blob 完全相同，本分支自基线以来没有改过其中任何一个；lint 配置（`host/Cargo.toml`、`host/clippy.toml`、`host/rust-toolchain.toml`、`host/Cargo.lock`）也与基线相同。`host/src/distill/` 下 0 条。
- **与 `upstream/dev`（`969eab9e7`）的关系：不相同。** 这 18 个文件里 11 个在 upstream 不存在，7 个与 upstream 的版本不同，都是本 fork 自有或较旧的内容。所以这个红项是 fork 基线相对固定工具链已有的问题。
- **依据的范围：** 以上由“被标记的文件与配置都和基线相同”推出；没有单独在基线 `78e92d3b0` 上跑过 clippy。
- **处理：** 修这些诊断要改十几个与推荐无关的文件，不在本次范围内，是否处理由合并方决定。

  | 文件（`host/` 下） | 诊断数 | 与 `upstream/dev` 比 |
  | --- | --- | --- |
  | `src/chat/visuals.rs` | 4 | upstream 无此文件 |
  | `src/agent/bot/fallback.rs` | 4 | 内容不同 |
  | `src/plugins/bridge.rs` | 6 | upstream 无此文件 |
  | `src/chat/group.rs` | 3 | 内容不同 |
  | `src/agent/fallback/mod.rs` | 2 | 内容不同 |
  | `src/plugins/compat.rs` | 2 | upstream 无此文件 |
  | `src/agent/profile_sync.rs` | 2 | upstream 无此文件 |
  | `src/chat/manage/groups.rs` | 2 | upstream 无此文件 |
  | `src/agent/bot/queue.rs` | 1 | 内容不同 |
  | `src/agent/bot/mod.rs` | 1 | 内容不同 |
  | `src/plugins/ui.rs` | 1 | upstream 无此文件 |
  | `src/plugins/supervisor.rs` | 1 | upstream 无此文件 |
  | `src/plugins/rpc.rs` | 1 | upstream 无此文件 |
  | `src/network/remote_share.rs` | 1 | upstream 无此文件 |
  | `src/chat/group/rooms.rs` | 1 | 内容不同 |
  | `src/agent/fallback/pool.rs` | 1 | upstream 无此文件 |
  | `src/agent/bot/updates.rs` | 1 | 内容不同 |
  | `src/plugins/mod.rs` | 1 | upstream 无此文件 |
  | 合计 | 35 | 11 个 upstream 无，7 个内容不同 |
