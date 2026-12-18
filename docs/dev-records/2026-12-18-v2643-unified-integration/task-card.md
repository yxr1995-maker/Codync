# Task Card: 统一整合 Codync Official v2.64.3 + Fork origin/main + Workflow R1 + Doc Workbench + 手动并发旋钮

- **日期**: 2026-12-18
- **目标分支 / 隔离 Worktree**: `integration/codync-v2643-all`（`/tmp/codync-wt-integration-v2643-all`）
- **合并源引用**:
  - Official `v2.64.3`: `34daa9c40752b839b3aaf1b5d930c03b557e457e`
  - Fork `origin/main`: `5648b220d3253f04452781857a44a83a41fa8fa1`
  - Workflow R1 (`fix/workflow-approvals-handoff`): `990ae394b3a4746b113950b0e0ae14fc4693570c`
  - Doc Workbench + Visual Session (`integration/doc-workbench-visual-session`): `b62267f72fd854a61385db23afc68bc0002c5e48`
  - 手动并发旋钮 (`feat/restore-manual-concurrency-dial`): `cf82eaf538d6dc69683b860605d126bae6db22a4`

## 目标
1. 以官方 `v2.64.3`（`34daa9c40`）为底座，按 Constraint #5 顺序依次合并 `origin/main`、Workflow R1、Doc Workbench + Visual Session、手动并发旋钮四条工作线。
2. 逐块手工消解全部三方冲突与架构耦合（含 `#1115` Fallback vs 多账号轮换池、`#1116`/`#1130` `Hold`/`Asker`/`thread_reply` vs `RelayContext`/`EX-15`、`pop_priority_user_batch` 与消息级 `Hold` 隔离、桌面端右侧面板 `sidePanels` 与 `RightWorkbenchPane`/`ArtifactView` 共存、`DetailsPanel.tsx` `SessionFlowView` 与 `Group concurrency limit` 共存、10 语言 JSON 无丢键合集），不采用 `-X theirs`/`-X ours` 整文件覆盖。
3. 保持版本号对齐官方 `2.64.3`（`python3 tools/bump-version.py check` == `2.64.3`），全仓库零个人本机路径与 bot UUID 泄露，完成后在同一隔离 worktree 最终提交上完成全栈测试与独立审计。

## 红线约束
- 严禁 `git push` 到远端，严禁运行 `build-mac-self.mjs` 或替换 `/Applications/Codync.app`，严禁修改本机数据库或生产服务端口。
- 严禁触碰主工作区、只读导入的 DW 整合 worktree 与用户保留分支/worktree。
- 代码与 `docs/dev-records/` 不写入任何个人 home 路径或 bot UUID。
