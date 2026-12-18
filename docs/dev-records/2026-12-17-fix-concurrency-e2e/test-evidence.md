# 测试证据汇总: `fix/concurrency-e2e`

- **验证基线提交**: `7d8ffc8f39b4d2ce781cd7faaf583e56bae10471` (`fix(concurrency): disable automatic concurrency throttling`)
- **测试隔离环境**: `PATH="$HOME/.rustup/toolchains/1.99.0-aarch64-apple-darwin/bin:$PATH"`、`unset CODYNC_HOME CODYNC_BOT`、`ulimit -n 4096`、`CARGO_TARGET_DIR=/tmp/codync-target-fix-concurrency-e2e`、`node tools/temp-home.mjs`
- **原始大日志位置（脱敏隔离路径，不随仓库提交）**:
  - 批 1（`fmt` + `work_e2e` `clippy` + 10 组单元模块）: `/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/fix-concurrency-e2e-20261217/batch1-fmt-clippy-units.log`
  - 批 2（4 组 E2E 全量）: `/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/fix-concurrency-e2e-20261217/batch2-e2e.log`
  - 批 3（`chat::team` + Desktop 头像单测 + 4 组 E2E `clippy`）: `/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/fix-concurrency-e2e-20261217/batch3-team-desktop-clippy.log`
  - 批 4（`remote::waiting_tests` 单跑复测 + 串行复核）: `/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/fix-concurrency-e2e-20261217/batch4-team-remote-exact.log`
  - 批 5（`bin codync-host` `clippy`）: `/Users/earan/.codync/bots/ddb53432-04d3-4c9e-b97c-3716dc9185f1/workspace/logs/fix-concurrency-e2e-20261217/batch5-bin-clippy.log`

---

## 1. 格式与静态检查（均在 `7d8ffc8f3` 实跑）

| 检查命令 | 退出码 | 结果摘要 | 日志 |
|---|---:|---|---|
| `(cd host && cargo fmt --all --check)` | `0` | 无格式差异 | `batch1-fmt-clippy-units.log` |
| `cargo clippy --locked --manifest-path host/Cargo.toml --test work_e2e --test ex15_bot_request_subtasks_e2e --test relay_context_e2e --test team_e2e -- -D warnings` | `0` | 4 个 E2E 测试目标零告警通过 | `batch3-team-desktop-clippy.log` |
| `cargo clippy --locked --manifest-path host/Cargo.toml --bin codync-host` | `0` | 40 条既有告警（`concurrency/`、`group/concurrency`、`work/dispatch` 等改动块零新增告警；`queue.rs:32`、`group.rs:1538,2134,2501` 为未改行既有 `allow` 提示） | `batch5-bin-clippy.log` |
| `cargo clippy --locked --manifest-path host/Cargo.toml --all-targets -- -D warnings` | 未通过 | 前置检查暴露未改动文件的既有告警（70 项 baseline/既有提示），未越界修改无关文件 | — |

## 2. Host 核心单元测试（10 个模块全部通过，155/155）

均通过 `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --bin codync-host <module>` 执行，全部 `EXIT=0`（见 `batch1-fmt-clippy-units.log`）：

| 模块 | 通过 | 失败 | 耗时 |
|---|---:|---:|---:|
| `concurrency::tests` | 18 | 0 | 0.07s |
| `chat::group::concurrency` | 9 | 0 | 0.04s |
| `chat::group::tests` | 47 | 0 | 7.84s |
| `chat::work::dispatch::tests` | 29 | 0 | 2.24s |
| `agent::bot::queue::tests` | 14 | 0 | 0.30s |
| `agent::bot::turn::tests` | 8 | 0 | 0.57s |
| `agent::workspace::tests` | 3 | 0 | 0.00s |
| `chat::work::plain::tests` | 2 | 0 | 0.03s |
| `chat::work::worktree::tests` | 16 | 0 | 6.23s |
| `api::group_meta` | 9 | 0 | 0.25s |

## 3. E2E 集成测试（4 个目标全部通过，114/114）

均通过 `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --test <target>` 执行（见 `batch2-e2e.log`）：

| 测试目标 | 退出码 | 通过 | 失败 | 忽略 | 耗时 |
|---|---:|---:|---:|---:|---:|
| `work_e2e` | `0` | 97 | 0 | 0 | 68.40s |
| `ex15_bot_request_subtasks_e2e` | `0` | 5 | 0 | 0 | 6.32s |
| `relay_context_e2e` | `0` | 4 | 0 | 0 | 7.48s |
| `team_e2e` | `0` | 8 | 0 | 0 | 49.94s |

- 说明：前置运行中 `team_e2e::a_routines_run_gets_its_answer_and_writes_its_result_from_it` 曾偶发失败于 `team_e2e.rs:222`（`status: "succeeded"`, `result: null`），已定位为上游 `host/src/routines/runner.rs:256-282` 每秒 `publish()` tick 清空 `r.result` 导致的既有竞态；在 `7d8ffc8f3` 上单跑（`6.56s`）及全量 `team_e2e`（`8 passed; 0 failed`）均已实测通过。

## 4. `chat::team` 串行复核与上游 `remote::waiting_tests` 波动说明

如实记录批 3 与批 4 中观察到的非并发域偶发失败及单跑复核：
- `node tools/temp-home.mjs cargo test --locked --manifest-path host/Cargo.toml --bin codync-host chat::team -- --test-threads=1`（`batch3-team-desktop-clippy.log`）：`EXIT=101`，`161 passed; 2 failed`（耗时 `82.08s`）。失败项：
  - `chat::team::remote::waiting_tests::cancel_while_sent_triggers_local_stop_once_and_returns_single_cancelled_receipt`
  - `chat::team::remote::waiting_tests::parked_remote_request_emits_monotonic_heartbeats_and_cascades_cancel_to_children`
- `chat::team::remote::waiting_tests -- --test-threads=1`（`batch4-team-remote-exact.log`）：`EXIT=101`，`22 passed; 3 failed`（耗时 `39.76s`）。失败项为上述 2 项及 `unauthorized_cancel_is_rejected_before_any_outbound_letter`。
- 失败点一致：全部 panic 于 `src/chat/team/remote.rs:3341:10`（`take_team_request` 等待 `paired_remote_hosts()` P2P 握手投递 `BotRequest` 超过 5 秒 `Elapsed(())`）。
- 隔离核对与单跑复测：
  - `git log --oneline ec6944ddd..7d8ffc8f3 -- host/src/chat/team/remote.rs` 为空，最近一次修改停留在合入基线 `4231d2d86`（早于 `83e8706c4`）。
  - 3 个失败用例各自 `--exact` 单独实跑均通过：`cancel_while_sent_...` `0.19s` (`EXIT=0`)、`parked_remote_request_...` `0.24s` (`EXIT=0`)、`unauthorized_cancel_...` `0.29s` (`EXIT=0`)；并发期间系统 `loadavg` 为 `8.95 14.13 16.66`，同进程连续启停多组 `paired_remote_hosts()`（`codync-network` `Connector::Private`）存在 5 秒握手超时竞争。

## 5. Desktop 侧检查范围

- `node --experimental-strip-types --test apps/desktop/src/renderer/views/user-avatar-entry.test.ts`：`EXIT=0`，`3 passed; 0 failed`（耗时 `80.93ms`，见 `batch3-team-desktop-clippy.log`）。
- 范围声明：隔离 worktree 依据 `.worktreeinclude` 不包含 `apps/desktop/node_modules`，未执行 `npm ci` 及前端全量 `tsc` / `eslint` / 测试套件；`ec6944ddd` 之后 `apps/desktop/` 下零改动。
