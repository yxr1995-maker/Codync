# Dev Log: distill 推荐质量修复

## 审计（修复前，基线 `78e92d3b0`）

链路：`host/src/chat/work/mod.rs` 的任务结束钩子 → `distill::on_task_finished` → `distill_trajectory`（触发门槛、指纹、去重、草稿）→ kv 持久化 → `host/src/api/distill.rs` 的 7 个 RPC → 桌面端 `SkillProposalsSection` / `WorkflowDraftsSection`。该功能只在 fork 上，upstream `dev`（`969eab9e7`）没有此链路，也没有相邻 issue/PR。

实测到的根因：

1. **单次任务就推荐**：`TriggerPolicy` 默认 `minToolSteps = 4`、`minSubstantiveSteps = 2`、`minReworkSteps = 1`，`MultiStepToolExecution` / `ReworkRecovery` 任一满足即触发；一次 4 步成功任务就会产出待确认 Skill + 草稿。
2. **拒绝不沉淀**：拒绝只改/删提案本身，模式索引不记录“已拒绝”，同类工作下一次成功会再生成新的 Pending。
3. **指纹含工具**：`pattern_fingerprint` 把工具名一起哈希，同类工作换一种工具就不算重复（修复过程中发现）。
4. **Skill 正文是拼装**：description 固定为 `Use when handling: … Tools: a, b.`；正文 `## Converged Steps` 只是“步骤标题 + 原始命令”，`## Pitfalls & Guardrails` 是 `Avoid failing/reworked step: …`。
5. **Workflow 草稿是工具调用回放**：每个保留下来的工具调用一个 Agent 节点（读文件、改文件、跑命令各一步），审批按步骤逐个插入；审批匹配是 tool+kind+title+input 的子串匹配（读 `deploy.yaml` 也算 deploy，模式 `rm` 会命中 `format`）。
6. **RPC 默认值**：`distillApproveWorkflowDraft` 省略 `enable` 时默认 `true`（桌面端总是显式传 `false`，但其他调用方会直接启用）。

## 修复

### 1. 拒绝后沉默，可重新开启

- `store::PatternEntry` 增加 `dismissed: Dismissed { skill, workflow }`（`serde(default)`，旧记录照常加载）。
- `dismiss_skill_proposal` / `dismiss_workflow_draft` 先 `mark_dismissed`，删除提案也保留这条答案；两者互不影响。
- `distill_trajectory` 在触发后读取 `dismissed_for`：已拒绝的目标不再生成；两个目标都被拒绝时返回 `skipReason = dismissed`。
- 重新开启：`distillTrajectory` 带 `force: true` 时调用 `store::allow_pattern_again` 清除该模式的拒绝记录，并立即生成新的待确认项；此后同类工作照常推荐。宿主 API 可达；桌面端目前没有按钮（见 handoff 未决项）。

### 2. 重复且成功才推荐

- `TriggerPolicy` 默认改为 `minRepeatCount = 2`，三个旧字段保留在线上结构里（兼容旧调用方），不再参与判断；`TriggerPolicy::min_repeat_count()` 下限强制为 2。
- `evaluate_trigger`：失败/停止/运行中 → `notDone`；无工具调用 → `simpleConversation`；只有读/搜索/思考 → `nothingToKeep`；成功次数（不同 taskId）不足 2 → `belowThreshold`；否则 `repeatedPattern`。
- `TriggerReason` 三个变体保留以加载旧记录，只产出 `RepeatedPattern`。
- 指纹只哈希 title + brief 的词元（最多 64 个），不含工具：同一件事换工具仍是同一模式。
- 同一模式最多一个待确认 Skill 提案 / 一个待确认 Workflow 草稿（按指纹查，不再按 taskId）。

### 3. Skill 正文与 description

- description：`When asked to {brief}`（中文任务为 `当用户要求{brief}`），空时用中性后备句；不含工具清单。
- 正文按任务语言（CJK 字符数 vs 拉丁字母数）输出中英一致的章节：`## When to use / ## 使用时机`、`## You need / ## 准备`（读取步骤的输入 + brief 中的文件名）、`## Steps / ## 步骤`（目标 + “For example: 命令”）、`## Watch out / ## 注意`（失败/重试/回滚尝试）、`## Check / ## 检查`（任务结果）。
- 更新已有 Skill 时仍以 `## Distilled Update: {name}` 追加合并，幂等。

### 4. Workflow 草稿

- 图：`t_start`（manual）→（有对外影响时）`ap_1` → `step_1`（源 bot，task = 标题 + brief + `Done when: 结果`）→ `out_notify`。
- 审批判定只看成功路径上“做过事”的步骤：工具名/命令程序名（`./deploy.sh` → `deploy`、`git push`）按整段匹配，命令文本按短语匹配；读步骤的输入不算证据。默认规则补上 `mail` / `sendmail` / `curl` / `ssh` 等程序名，去掉裸 `deploy` / `部署` 文本短语（改为程序名与 `npm run deploy` 等短语）。
- `crossBotIds` 为空（草稿只引用源 bot）；`approvalCheckpoints`、`pruneStats`、`graph`、`script` 字段不变，桌面端展示继续可用。
- `distillApproveWorkflowDraft` 省略 `enable` 时默认 `false`。

## 测试

- 新增 `host/src/distill/quality_tests.rs`（25 个用例，覆盖四项的新行为、拒绝/重开、指纹、双语、以及三项既有契约）。修复前 24 个用例中 16 个失败（`cargo test --bin codync-host distill::quality_tests`，exit 101）；第 25 个指纹用例在修复前没有干净的红记录，原因见 `test-evidence.md`。
- 修复后 `cargo test --bin codync-host distill` → 34 passed，exit 0；`cargo fmt --check` → exit 0；改动文件 clippy 0 诊断（仓库级既有诊断见 `test-evidence.md`）。
- 全量 `cargo test --bin codync-host` → 2654 passed、3 failed（均为未触碰模块的环境相关失败），详见 `test-evidence.md`。
- 既有 `host/src/distill/tests.rs` 与 `host/src/api/distill.rs` 的 RPC 测试改为“两次成功任务”并断言新图/新正文。
- 四件套记录：`task-card.md`、`dev-log.md`、`test-evidence.md`、`release-checklist.md`。

## 备注

- 临时审计 worktree 与探针测试已删除，未进入本分支。
- 未改 App 源、DB schema、用户已有 Skill/Workflow、生产配置；未 push / PR / 合并 / 打包。

## 独立验收后的计数缺陷修复（起点 `041dcc8b8`）

- 根因：模式计数的写入入口在 `distill_trajectory` 里，只判断任务 `Done` 且有工具步骤；`did_something` 只在后面的 `evaluate_trigger` 里挡推荐。于是只读成功任务先写进 `distill:patterns`，下一次实质动作成功时 prior 已为 1，直接满足两次门槛。一次只读 + 一次实质动作就能触发推荐。
- 改法：把 `did_something` 前置到计数入口，只有成功、有工具步骤、且至少有一个成功的非只读非回滚步骤的任务才记录；其余任务（失败、停止、只读）不写入模式索引。返回的成功数由只读的 `prior_success_count` 给出，口径与 `record_pattern_and_prior_count` 一致，按本次 `taskId` 排除自身。
- 连带修正：只读轨迹不该把自身算作一次成功，`evaluate_trigger` 对 `NothingToKeep` 返回传入的已有成功数，不再加 1。触发判断没有变化；`pattern_occurrences` 现在不虚报。
- 回归测试：只读 + 实质各一次不触发；两次实质才触发；只读反复不触发；失败 / 停止不计数；已计数的任务以只读形式重报不重复计数。红色与绿色的命令、计数和退出码见 `test-evidence.md` 第 7 节。
- 未扩张范围：没有加 UI 的 force re-open 按钮，没有清理既有的待确认 Skill 提案 / Workflow 草稿；数据原样保留。
- 提交前在固定工具链 `1.99.0` 上复核：`fmt`、`distill::quality_tests`（30 passed）和 `distill`（39 passed）通过；`clippy --bin codync-host -- -D warnings` 未通过，35 条诊断都在本分支未改动的 18 个基线文件里，`distill` 下 0 条，交由合并方决定。此前把这些红项归因于本机 Homebrew `1.97.1` 工具链的说法不成立，已更正；详见 `test-evidence.md` 第 7.1 节。
