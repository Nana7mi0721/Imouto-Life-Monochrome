# M12–M17 统一候选与验收准备

> **RC2 后更新**：下文是 `714e4d129881c0d68af1b34b77d37eeab5200624` 的构建记录和操作顺序。该提交六项 CI 和三端候选复验已通过，实机验收仍未完成。RC2 不包含后续 [F4 修复](../frontend/GODOT_015_PARITY.md)。勿复用 RC2 版本号覆盖存量包；下一批需用新版本和同一新提交，补测 F4、F11、Alt+Enter 交替操作以及完整输入与存档恢复流程。

2026-12-30。M12–M16 的实现、开发检查及既有独立复核待办已收尾；M17 的平台隔离通过开发复核，最小宿主预研形成暂缓完整移植的结论。按用户最新安排，本批只准备 Windows、Android、iOS 三端候选，候选版本使用 `0.2.0-rc2`。macOS、Linux/SteamOS、HarmonyOS NEXT 未纳入本批，设备项目保持待测。当前先修复远端 CI 的离屏测试失败；通过同提交检查后再构建，尚未冻结包哈希。仓库基础版本仍为 0.1.5。

## 同批来源

以包含 [M17 收尾](../milestones/M17_OHOS_FEASIBILITY.md)与本文件的本轮代码提交作为准备基线。实际启动构建前，记录干净工作树的完整 `git rev-parse HEAD`；所有交付包使用同一提交，旧 rc1 不能视为本轮修复后的包。构建号须按现有清单重新分配，不能把早期计划中的 201 当作当前已占用或已验证值。

本地证据目录使用 `work/out/acceptance/<完整提交>/`，包含来源、实际版本与构建号、逐包 SHA-256、构建回执、只读审计和设备步骤。未取得真实证据的字段保持空值或待测，不为旧包补写本轮身份。

## 准备条件与交付范围

| 对象 | 预期候选 | 当前条件与待办 |
|---|---|---|
| Windows x64 | ZIP 与 NSIS | 本机开发检查及既有合成安装器测试通过；待同提交候选构建、升级与干净账户验收 |
| Android arm64-v8a | 正式签名 Release APK | NDK 开发检查通过；同提交 CI 和同签名隔离升级分别记录 |
| iOS arm64 | 仅 full IPA | 同提交 macOS 工作流、精确请求身份、Metal 实测与完整链接待执行；内部 engine-only IPA 不作为交付物 |
| macOS arm64 | 未纳入本批 / 待测 | 保留 macos-check 原生链接与合成打包检查；实机、签名/公证以后补测 |
| Linux x86_64 | 未纳入本批 / 待测 | 保留 linux-check 原生链接与合成打包检查；原生候选及最低实测系统以后补充 |
| SteamOS | 未纳入本批 / 待测 | Steam Deck 游戏模式、Steam Input、60/90 Hz、休眠与功耗以后补测 |
| HarmonyOS NEXT | 本批不纳入候选 | 缺目标标准库及 SDK，winit / cpal 后端未适配；[预研](../milestones/M17_OHOS_FEASIBILITY.md)不能代替可运行 HAP |

本批使用 `release` 宏，仅构建和复验 Windows、Android、iOS。Windows 上的 `release-all` 会强制核对已有同提交 macOS / Linux 产物，不用于本批。macos-check / linux-check 继续保留，CI 通过不能代替设备验收。当前没有通过发布闸门的可下载清单。

## 集中执行顺序

1. 修复 CI 失败并提交推送；确认同提交六个 CI job 全绿后记录来源完整 SHA。用户原有未跟踪文件留在本地，不纳入构建来源，受版本控制的文件须无改动。真实 Data、零售种子和签名材料保持在受控本地位置。
2. 用[统一入口](PACKAGE_TUI.md)执行 `release` 预检，核对 `0.2.0-rc2`、新分配的构建号、Data、正式 Android 签名、iOS Actions 身份及 NSIS 环境。Windows 必须同时生成 ZIP 与 NSIS；缺失 NSIS 时不能将便携包算作两项均完成。
3. 集中构建三端候选；iOS 仅交付注入 Data 和字体后的 full IPA。将版本、构建号、同提交回执、审计及逐包哈希归档到 `work/out/acceptance/<完整提交>/`。执行 `release --verify-only` 和候选 Windows 程序的隔离离屏基准，缺件或来源不一致先修复。
4. 将同一批候选交给设备和干净账户验证，填写[任务书第 8 节](MULTIPLATFORM_RELEASE_TASKS.md#8-如何验证和交接)。优先检查 Windows 升级卸载保档和中文空格路径启动、Android 同签名升级及返回/触控/文件选择器、iPhone/iPad 旋转与生命周期/音频恢复，以及 Windows → Android → iOS → Windows 的 ZIP 与每跳单槽存档往返。真实失败保持失败，缺测设备单列待测。
5. 本批三端满足条件后冻结每包哈希，形成 M16-06 报告；macOS、Linux/SteamOS、HarmonyOS NEXT 明确标为未纳入本批 / 待测。验收与发布分别处理，发布仍需用户当轮明示授权。

以下为本批入口。先预检，通过后构建，再只读复验；实际路径及可信输入按 [PACKAGE_TUI.md](PACKAGE_TUI.md) 配置。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
python tools/package_tui.py --profile release --version 0.2.0-rc2 --dry-run
python tools/package_tui.py --profile release --version 0.2.0-rc2 --verify --yes
python tools/package_tui.py --profile release --version 0.2.0-rc2 --verify-only
```

本轮开发证据在 `work/out/m17-checks/integration/`，包含 Rust 2,174 项、真实数据模式 555 项、工具 162 项（1 平台跳过）、打包 230 项、交叉检查与存档摘要。真实候选、设备和性能项目仍待执行。
