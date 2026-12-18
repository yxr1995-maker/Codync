# 合入检查清单: `v2.64.3` 四线统一整合 (`integration/codync-v2643-all`)

- [x] 官方基线对齐 `v2.64.3` (`34daa9c40752b839b3aaf1b5d930c03b557e457e`)，`bump-version.py check` 输出 `2.64.3`
- [x] 四条工作线按顺序独立提交整合：`origin/main` (`5648b220d`) -> Workflow R1 (`990ae394b`) -> Doc Workbench + Visual Session (`b62267f72`) -> 手动并发旋钮 (`cf82eaf53`)
- [x] 所有三方冲突逐块手工合并（Zero `-X theirs` / `-X ours` 整文件覆盖）
- [x] 10 个 `CodyncKit/Resources/Languages/*.json` 无丢键精确合并（3,649 keys）
- [x] Fork 红线保留：无用户气泡头像、单插话入口、sidebar-only 群控、`SCHEMA = 18` 不动、手动并发旋钮与禁用自动限流、`SLOW` 刹车关闭、多账号轮换池与 `profile_sync`、`EX-15`/`RelayContext`
- [x] 修复 `fallback_resend_e2e` 唯一失败用例（`645b804d6`），并在 Code HEAD 完成 Host `fmt`/`clippy`/`codync-agent`/20 核心单测作用域（含 `chat::team` 单跑补验）/13 组 E2E（220/220）及 Desktop `typecheck`/`lint`/`npm test`（1526/1526）/`build`/7 项 Playwright E2E（14/14）实测
- [x] `repo-lint` 增量 0 违规核验完成，`LICENSE_LIBERATION` 第三方文件保持与基线 `5648b220d` 同一 blob SHA（`aba73e8a403084a93a245ca00e4a0db007886e0a`）并做豁免说明
- [ ] iOS（`BLOCKED / 未获取`：缺完整 Xcode/`actool`）与 Android（`未跑完整测试`：缺 JDK/`gradle`）待在完整 CI Runner 环境补跑
- [x] 全部提交经 `.githooks` 校验，仓库内无个人路径、bot UUID 或密钥泄露
- [x] 严守隔离边界：未推送任何远端、未打包/替换 `.app`、未修改用户数据库或运行服务
- [ ] **独立验收官核验**：`待独立验收官核验`
