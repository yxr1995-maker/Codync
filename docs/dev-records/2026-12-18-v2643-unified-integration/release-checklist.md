# 合入检查清单: `v2.64.3` 四线统一整合 (`integration/codync-v2643-all`)

- [x] 官方基线对齐 `v2.64.3` (`34daa9c40752b839b3aaf1b5d930c03b557e457e`)，`bump-version.py check` 输出 `2.64.3`
- [x] 四条工作线按顺序独立提交整合：`origin/main` (`5648b220d`) -> Workflow R1 (`990ae394b`) -> Doc Workbench + Visual Session (`b62267f72`) -> 手动并发旋钮 (`cf82eaf53`)
- [x] 所有三方冲突逐块手工合并（Zero `-X theirs` / `-X ours` 整文件覆盖）
- [x] 10 个 `CodyncKit/Resources/Languages/*.json` 无丢键精确合并（3,649 keys）
- [x] Fork 红线保留：无用户气泡头像、单插话入口、sidebar-only 群控、`SCHEMA = 18` 不动、手动并发旋钮与禁用自动限流、`SLOW` 刹车关闭、多账号轮换池与 `profile_sync`、`EX-15`/`RelayContext`
- [x] 全部提交经 `.githooks` 校验，仓库内无个人路径、bot UUID 或密钥泄露
- [x] 严守隔离边界：未推送任何远端、未打包/替换 `.app`、未修改用户数据库或运行服务，交付独立审计官只读复核与最终全栈报告
