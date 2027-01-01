# M12–M17 统一候选与验收准备

> **最新状态口径（`0.2.0` 开发主干）**　最新已发布的 GitHub Release 仍为 `v0.1.5`；当前 `master` 为 `0.2.0` 开发主干。六端（含 HarmonyOS NEXT）打包入口已整合至 `tools/package_tui.py`（`--profile release-six`，支持 `--platforms` 与 `--reuse-latest`），包括 `linux-shell-build.yml` + 本地 `linux-packager` 极简 Docker、`macos-shell-build.yml` + 本地离线 `.app.zip`，以及 `release_audit.py --platform ohos-shell` / `artifact_verify.verify_ohos_hap`。各端原生宿主位于 `platforms/{android,harmony,ios,linux,macos}/`，统一产物输出至顶层 gitignored `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`。下文 2026-12-31 三端表格保留为历史实测证据，设备验收与发布闸门均未完成，**未获用户当轮明示授权前不得发布 `v0.2.0`**。
>
> Windows 上六端使用 `release-six`（主菜单回车或 `1`）；三端使用 `release`；四端入口 `release-four` 保留用于原生 Linux 审计。Linux 可通过 `IMOUTO_LINUX_AUDIT_IMAGE` 指定本机预先准备的镜像，执行断网只读 `unsquashfs` 检查；CI + Docker 路径使用 `linux-shell-build.yml` + `tools/package/linux-packager/`。交互主菜单按 `5` 进入高级菜单。

> **RC2 后更新**：下文是 `714e4d129881c0d68af1b34b77d37eeab5200624` 的构建记录和操作顺序。该提交六项 CI 和三端候选复验已通过，实机验收仍未完成。RC2 不包含后续 [F4 修复](../frontend/GODOT_015_PARITY.md)。勿复用 RC2 版本号覆盖存量包；下一批需用新版本和同一新提交，补测 F4、F11、Alt+Enter 交替操作以及完整输入与存档恢复流程。

历史记录（2026-12-30）。M12–M16 的实现、开发检查及既有独立复核待办已收尾；M17 的平台隔离通过开发复核，最小宿主预研形成暂缓完整移植的结论。当时按用户安排只准备 Windows、Android、iOS 三端候选，候选版本使用 `0.2.0-rc2`。macOS、Linux/SteamOS、HarmonyOS NEXT 当时未纳入本批，设备项目保持待测；当时先修复远端 CI 的离屏测试失败，尚未冻结包哈希。该段保留 RC2 证据，当前范围以本文开头的 0.2.0 更新为准。

## 同批来源

以包含 [M17 收尾](../milestones/M17_OHOS_FEASIBILITY.md)与本文件的本轮代码提交作为准备基线。实际启动构建前，记录干净工作树的完整 `git rev-parse HEAD`；所有交付包使用同一提交，旧 rc1 不能视为本轮修复后的包。构建号须按现有清单重新分配，不能把早期计划中的 201 当作当前已占用或已验证值。

本地证据目录使用 `work/out/acceptance/<完整提交>/`，包含来源、实际版本与构建号、逐包 SHA-256、构建回执、只读审计和设备步骤。未取得真实证据的字段保持空值或待测，不为旧包补写本轮身份。

## 本轮三端结果（2026-12-31）

| 平台 | 产物 | 构建号 | SHA-256 |
|---|---|---:|---|
| Windows x64 | `ImoutoLife-0.2.0-shell-windows-amd64.zip` | 202 | `a85d31ae989ed43ccde56c1f76b7861e529ba85fa442d88eb4ec2ec2f7d9d397` |
| Windows x64 | `ImoutoLife-0.2.0-shell-windows-amd64-setup.exe` | 202 | `37b0d8e2e273c35f1c4c2491cb210bf0864fd214e1aad568beb6ad6d2040051e` |
| Android arm64-v8a | `ImoutoLife-0.2.0-shell-android-arm64.apk` | 202 | `7d2e6d0c54e009185547b4b05018daeb72ef012121e061f675967be8db033b45` |
| iOS arm64 | `ImoutoLife-0.2.0-shell-ios-arm64-full.ipa` | 201 | `35e20ef24bb776946ec3c6c631ee80e7482d54f0626c87946480acdfbb14cbf0` |

三端同源提交为 `2d68ffe01c6b7e9a5327ab44a2173b9e3b93ed0b`，iOS Actions run 为 `52941180782`。证据归档在 `work/out/acceptance/2d68ffe01c6b7e9a5327ab44a2173b9e3b93ed0b/`。Linux x86_64 包仍待补，设备验收与发布授权仍待完成。

## 准备条件与交付范围

| 对象 | 预期候选 | 当前条件与待办 |
|---|---|---|
| Windows x64 | ZIP 与 NSIS | 本机开发检查及既有合成安装器测试通过；待同提交候选构建、升级与干净账户验收 |
| Android arm64-v8a | 正式签名 Release APK | NDK 开发检查通过；同提交 CI 和同签名隔离升级分别记录 |
| iOS arm64 | 仅 full IPA | 同提交 macOS 工作流、精确请求身份、Metal 实测与完整链接待执行；内部 engine-only IPA 不作为交付物 |
| macOS arm64 | 本轮未纳入 / 待测 | 保留 macos-check 原生链接与合成打包检查；实机、签名/公证以后补测 |
| Linux x86_64 | AppImage 与 `tar.gz` | 本轮暂缓（本机 Docker Desktop 暂不可用）；保留 linux-check、同源审计和最低实测系统检查，设备验收待执行 |
| SteamOS | 本轮未纳入 / 待测 | Steam Deck 游戏模式、Steam Input、60/90 Hz、休眠与功耗以后补测 |
| HarmonyOS NEXT | 本轮不纳入候选 | 缺目标标准库及 SDK，winit / cpal 后端未适配；[预研](../milestones/M17_OHOS_FEASIBILITY.md)不能代替可运行 HAP |

本轮先执行 `release` 的三端流程；`release-four` 和 `release-all` 继续保留，待 Linux 可用后补四端。三端真实候选已构建并通过只读复验，设备验收尚未完成，当前没有通过发布闸门的可下载清单。

## 集中执行顺序

1. 修复 CI 失败并提交推送；确认同提交六个 CI job 全绿后记录来源完整 SHA。用户原有未跟踪文件留在本地，不纳入构建来源，受版本控制的文件须无改动。真实 Data、零售种子和签名材料保持在受控本地位置。
2. 用[统一入口](PACKAGE_TUI.md)执行 `release` 预检，核对 `0.2.0`、新分配的构建号、Data、正式 Android 签名、iOS Actions 身份及 NSIS 环境。Windows 必须同时生成 ZIP 与 NSIS；Linux 待 Docker Desktop 恢复后用 `release-four` 补齐 AppImage 与 `tar.gz`。
3. 在 Windows 上集中构建三端候选。iOS 仅交付注入 Data 和字体后的 full IPA。将版本、构建号、同提交回执、审计及逐包哈希归档到 `work/out/acceptance/<完整提交>/`。三端完成后执行 `release --verify-only` 和候选 Windows 程序的隔离离屏基准，缺件或来源不一致先修复；Linux 补齐后再执行四端 `--verify-only`。本轮三端已于 2026-12-31 完成，Windows 离屏基准 5/5 场景通过。
4. 将同一批候选交给设备和干净账户验证，填写[任务书第 8 节](MULTIPLATFORM_RELEASE_TASKS.md#8-如何验证和交接)。优先检查 Windows 升级卸载保档和中文空格路径启动、Android 同签名升级及返回/触控/文件选择器、iPhone/iPad 旋转与生命周期/音频恢复，以及 Windows → Android → iOS → Windows 的 ZIP 与每跳单槽存档往返（Linux 补齐后扩展）。真实失败保持失败，缺测设备单列待测。
5. 本轮三端满足条件后冻结每包哈希，形成 M16-06 报告；Linux、macOS、SteamOS、HarmonyOS NEXT 明确标为暂缓或未纳入本轮 / 待测。验收与发布分别处理，发布仍需用户当轮明示授权。

当前 0.2.0 三端入口先预检，通过后构建，再只读复验。实际路径及可信输入按 [PACKAGE_TUI.md](PACKAGE_TUI.md) 配置。

```bash
cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1
python tools/package_tui.py --profile release --version 0.2.0 --dry-run
python tools/package_tui.py --profile release --version 0.2.0 --verify --yes
python tools/package_tui.py --profile release --version 0.2.0 --verify-only
```

Linux 恢复后补齐入口（需先准备审计镜像）：

```bash
IMOUTO_LINUX_AUDIT_IMAGE=work/out/trusted/linux-audit-image python tools/package_tui.py --profile release-four --version 0.2.0 --dry-run
IMOUTO_LINUX_AUDIT_IMAGE=work/out/trusted/linux-audit-image python tools/package_tui.py --profile release-four --version 0.2.0 --verify --yes
IMOUTO_LINUX_AUDIT_IMAGE=work/out/trusted/linux-audit-image python tools/package_tui.py --profile release-four --version 0.2.0 --verify-only
```

以下 RC2 入口保留为历史证据，不能作为本轮版本或范围。

```bash
python tools/package_tui.py --profile release --version 0.2.0-rc2 --dry-run
python tools/package_tui.py --profile release --version 0.2.0-rc2 --verify --yes
python tools/package_tui.py --profile release --version 0.2.0-rc2 --verify-only
```

本轮开发证据在 `work/out/m17-checks/integration/`，包含 Rust 2,174 项、真实数据模式 555 项、工具 162 项（1 平台跳过）、打包 230 项、交叉检查与存档摘要。真实候选、设备和性能项目仍待执行。
