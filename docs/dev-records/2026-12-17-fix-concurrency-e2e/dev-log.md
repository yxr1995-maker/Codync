# 隔离开发日志: `fix/concurrency-e2e`

- **Worktree**: `/tmp/codync-wt-fix-concurrency-e2e`
- **Target Dir**: `/tmp/codync-target-fix-concurrency-e2e`
- **记录原则**: 仅保留改动定位、代码摘要、根因判定及脱敏日志索引；原始大日志保存在隔离日志目录。

---

## Commit 1: `972be3fe6b5e7653bb0933870cadc4cfecfba998`
`fix(concurrency,tests): prevent idle P3 starvation and align work_e2e`

### 诊断与改动摘要（3 文件，`+101/-30`）
1. `host/tests/work_e2e.rs`:
   - `a_thread_beside_another_in_one_repository_works_in_a_worktree_of_its_own`：判定为 Fork `SharedFolder(dir)` 串行保护与上游基线断言冲突。更新 `Sixth` 回落至 `dir`、`threadWorktrees=false` 及外部非 Git `plain_dir` 断言为等待 `SharedFolder` 锁释放后再执行，同时保留 `own`（`own_folder`）并行断言。
   - `a_task_added_while_answering_another_bot_reports_to_their_conversation_and_answers_it`：判定为 `83e8706c4` 合并保留 Fork EX-15（`request_wait` 聚合 `[Subtask results]`）与上游 v2.64.0 原生 `TaskChat::Group` 断言冲突。保留 EX-15 行为，将测试断言对齐到 `origin == "bot"`、`group.is_null()` 与双方会话中的 `[Subtask results]` 回复契约。
2. `host/src/concurrency/governor.rs` & `host/src/concurrency/tests.rs`:
   - 原 `tier_cap(Priority::P3Routine)` 在 1 分钟 `loadavg` 偏高判定为 `PressureLevel::High` 时直接归 `0` 导致两个 `P3Routine` E2E 饿死超时（先临时修为允许 1 槽空闲执行，随后在 Commit 2 按用户“关闭自动并发限制”指令整体取消自动限流）。

---

## Commit 2: `7d8ffc8f39b4d2ce781cd7faaf583e56bae10471`
`fix(concurrency): disable automatic concurrency throttling`

### 需求响应与改动摘要（10 文件，`+279/-581`）
响应用户最新指令“关闭自动并发限制，保留默认 16 并发及其他 Fork 功能”：
1. `host/src/concurrency/probe.rs`、`host/src/concurrency/mod.rs`、`host/src/concurrency/governor.rs`:
   - 移除 `hardware_cap`、`target_for_pressure`、`target_for_backpressure`、`tier_cap` 降载以及 `drop_debounce`/`recovery_cooldown`/`rise_debounce`/`step_up_interval` 升降档机制。
   - `GovernorState` 默认 `hardware_cap` / `current_budget` / `target_budget` 均为 `MAX_CONCURRENCY`（`16`），仅受显式 `CODYNC_MAX_CONCURRENCY` 限制（并尊重 `CODYNC_MAX_GROUP_CONCURRENCY` 与 `max_threads` / `max_concurrency`）。
   - 保留 `WorkIsolation::SharedFolder` 目录级串行锁、`P0Foreground` 1 槽保底及 `P0..P3` 优先级唤醒队列；保留 `record_backpressure` 只读遥测记录与 `ConcurrencyStatus` / `api::group_meta` 接口兼容。
2. `host/src/chat/group.rs`、`host/src/chat/group/concurrency.rs`:
   - 移除 `acquire_permit` 中 `runtime_pressure_cap == 1` 的强制串行阻塞循环与运行期硬件/内存限流；`host_concurrency_cap` / `runtime_pressure_cap` / `effective_concurrency` 默认直开至 `MAX_CONCURRENCY`（`16`），仅尊重显式环境变量与群 `maxConcurrency` 配置。
3. 单元测试同步更新:
   - `host/src/concurrency/tests.rs`、`host/src/chat/work/dispatch.rs`、`host/src/chat/group/concurrency_tests.rs`、`host/src/chat/group/tests.rs`、`host/src/agent/bot/queue.rs`：将原断言自动限流降档的测试重写为验证自动限流关闭、默认 `16` 并发、显式 env 上限、`SharedFolder` 串行及 `P0Foreground` 保底。

---

## 追加诊断：`team_e2e::a_routines_run_gets_its_answer_and_writes_its_result_from_it` 偶发失败根因
- 前置全量运行（`steps/483`）中该用例偶发失败于 `host/tests/team_e2e.rs:222`（`status: "succeeded"`, `result: null`）。
- 源码排查证实为**上游既有竞态**（非并发改动引入）：`host/src/routines/runner.rs:256-282` 的每秒 `publish()` tick 在投递通知后会主动置空 `r.result = None`（自 `5162c73fce` 起即如此），与 `team_e2e.rs:219-222` 查询 `routines` RPC 存在 1 秒时间窗竞争；`7d8ffc8f3` 单跑该用例已 6.56s 通过，未改动 `routines` 或 `team_e2e.rs` 以保持最小修复范围。
