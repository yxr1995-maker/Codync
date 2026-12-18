# 开发与合并日志: Codync v2.64.3 四线统一整合

## 1. 整合提交链（基于 `v2.64.3` `34daa9c40`）
1. `569403a8f` — `merge: combine official v2.64.3 with fork origin/main`（合并 `5648b220d`）
2. `5ab648b60` — `merge: integrate workflow approvals and handoffs R1`（合并 `990ae394b`）
3. `13542a866` — `merge: integrate doc workbench and visual session`（合并 `b62267f72`）
4. `f82fb2ab4` — `merge: restore manual concurrency controls`（合并 `cf82eaf53`）
5. `ab40515c6` — `chore(integration): clean lints, sanitize records, add v2.64.3 logs`（清理历史 `2026-12-17-fix-concurrency-e2e` 记录脱敏、消除 `outbox.rs` 与 `fallback/mod.rs` clippy 告警并建立 `2026-12-18-v2643-unified-integration` 初始记录）
6. `645b804d6` — `fix(bot): return cleanly from fallback when Step 0 reconfigures`（最小修复 `fallback_resend_e2e` 中 `setChatModel` 回退路径与 Fork `BUG-17A` 耦合，并补充单元测试覆盖）
7. 终态文档记录提交 — 补齐 `2026-12-18-v2643-unified-integration` 四件套最终实测结果与独立验收占位符（纯文档提交，代码与 `645b804d6` 零差异）

## 2. 关键三方冲突与架构消解
1. **Fallback 机制（`#1115` vs Fork 多账号轮换池 + `profile_sync` + `BUG-17A`）**:
   - 采纳官方 `v2.64.3` 取消 3 条上限、同账号跨模型复用及 `#1083` resend 守卫 (`self.hold_until(*at)`)。
   - 保留 Fork 独有多账号轮换池 (`*_in`、`pool`、`rotationPool`、`profile_sync`、Antigravity/Cursor synthetic error fallback 链路) 及双侧测试，并在 `fallback/mod.rs` 为仅测试使用的 `model_for`/`shares_login`/`step_rest` 添加 `#[cfg_attr(not(test), expect(dead_code, reason = ...))]`。
   - **最小返工修复（`645b804d6`）**：`BUG-17A`（`2be5dd7eb`）在 `host/src/agent/bot/queue.rs` `Cmd::Reconfigure` 中直接用 `on_step0 || primary_changed` 提前切回 Step 0，导致官方 `setChatModel`（`update_bot` + `Cmd::SwitchBack`）在 fallback 已有活跃 `session_id` 时被 `switched_by_user` 误判为手动切换（输出 `"Context handoff pending: Codex → Custom command"`, `back: false`, `manual: true`）并吞掉后续 `Cmd::SwitchBack`。现调整为：`Cmd::Reconfigure` 保持按 `on_step0` 决定 `cfg`，在 `settle_chain(&old)` 之后若 `!on_step0 && primary_changed` 则调用 `Actor::return_after_primary_change`（仅当 `self.relay.moved.is_none()` 时走幂等 `self.switch_back()`，既满足 `BUG-17A` 立即回切 Step 0 并清空 `fallback.on` / `agent_step`，又保持 `#783` `a_move_that_comes_back_round_to_the_agent_it_left_says_nothing` 不误报，并令 `fallback_resend_e2e` 全绿）。
2. **`#1116` / `#1130` (`Hold`, `Asker`, `thread_reply`) vs Fork `RelayContext` / `EX-15` / `B5` 优先级队列**:
   - 将 `origin/main` 与 `v2.64.3` 对 `team.rs`、`conversation.rs`、`remote.rs`、`restart.rs`、`assistant.rs`、`work/mod.rs` 统一为 `thread_reply::Asker` + `Hold` + `RelayContext` + `request_wait`；在 `replied()` 取 `access::stricter(access, conversation::carry(...))`。
   - `queue.rs` 的 `pop_priority_user_batch_with` 同时满足 `B5` 用户消息优先与 `#1116` 不同 `Hold` 级别分轮不混批，修正 `drain_pending_turns_to_queue` 对 `Cmd::TaskAnswer { prompt, hops, access, question }` 字段透传，并统一 `resumes()`（`active_request.is_none() && !held.conversation`）。
   - `turn.rs` 同时保留 `turn_carried`、`thread_turn_starts`、`leave_gone_folder`/`enter_worktree`、`Turn::Request` / `request_wait::begin_turn` 及 fallback 换号后 `hold_to_ceiling()` 重算。
   - 将 `remote.rs` 群成员直派安全提示从手写 `[Codync security note:...]` 改为 `NoteKind::Network.element().ours(...).data(...)` 以满足 `prompt-format`。
   - 修复 `conns.rs` 错误日志 `error = format!("{e:#}")` 及 `outbox.rs` 合并重复分支告警。
3. **Desktop UI 四线集成**:
   - `ChatView.tsx` / `ChatSidePanel.tsx` / `library.css`: 保留 `v2.64.3` 的 `sidePanels`/`useModel`/`useReading(..., artifactId === null)`/`ArtifactView kept` 与 Doc Workbench `RightWorkbenchPane`/`SideAskPanel`/局部选区回填（`applySideAskToDraft`）及 `ec6944ddd` 无用户头像；`ThreadChat.tsx` 统一传 `ownerBotId={bot.id}` 与 `openArtifact={openArtifact}`。
   - `NavRail.tsx`: 保留 `v2.64.3` `OpenThread` 异步返回 `Promise<boolean>` 与 Workflow R1 `OpenWorkflow`。
   - `DetailsPanel.tsx`: 同时保留 `SessionFlowView`/`PluginPreviewAnchor` 与 `Group concurrency limit` 手动旋钮及 `Limits.tsx` `Threads at once`。
   - `host/src/store/entries.rs`: 将 Workflow R1 `workflowApproval.status = 'pending'` 合入 `v2.64.3` 的 `json_valid` 索引兼容 `WAITING_CARD` 并保留 `UNREAD_MESSAGE`/`CONTENT_REV`。
   - `apps/ios/Kit/Sources/CodyncKit/Resources/Languages/*.json`: 10 种语言无丢键精确合并，每份总计 3,649 个键（`v2.64.3` + `origin/main` 3,522 → +WF-R1 3,525 → +DW 3,649）。
4. **隐私与脱敏**:
   - 清理 `docs/dev-records/2026-12-17-fix-concurrency-e2e/{release-checklist,task-card,test-evidence}.md` 中既有的 8 处本机路径/UUID，新增记录全数使用脱敏占位符，并移除 `task-card.md` 中的临时目录绝对路径。
