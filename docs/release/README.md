# 发布流水线与资产管理（docs/release）

本目录包含现行六端（Windows / Android / iOS / HarmonyOS NEXT / Linux / macOS，含 `linux-ci` / `macos-ci` 与原生路径）纯 Rust `wolf-shell` 打包流程、资源封包规范、仓库资产台账及发行准备任务。

> **版本口径**：最新已发布的 GitHub Release 为 `v0.1.5`；当前 `master` 为 `0.2.0` 开发主干。未经用户当轮明示授权，不得创建/推送 `v*` tag、创建或编辑 GitHub Release 或上传任何发布资产。
> **历史 Godot 流水线归档**：原 Godot 4.7.2 / `wolf-gdext` 打包文档与脚本（`GODOT_TEMPLATE.md`、`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`ios-unsigned.yml` 等）已从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。

## 文档清单

| 文档 | 状态 | 核心内容 |
|---|---|---|
| [MULTIPLATFORM_RELEASE_TASKS.md](MULTIPLATFORM_RELEASE_TASKS.md) | **M12–M16 开发与复核收尾，M17 预研形成结论** | M12–M17 六端（含 HarmonyOS NEXT）任务依赖、改动范围、候选包验证与实机证据表 |
| [COMBINED_ACCEPTANCE.md](COMBINED_ACCEPTANCE.md) | **统一准备，真实候选未冻结发布** | 同批来源、六端缺件与主机条件、集中构建和整体验收顺序 |
| [M14 macOS 专题](../milestones/M14_MACOS_APP_DMG.md) | **开发检查与代码复审通过** | 原生 arm64 应用、DMG、桌面行为和审计；另已接入 `macos-shell-build.yml` + 离线 `.app.zip` |
| [M15 Linux 与 SteamOS 专题](../milestones/M15_LINUX_STEAMOS.md) | **开发检查及独立最终复核通过** | AppImage、便携包、掌机输入与 XDG 路径；另已接入 `linux-shell-build.yml` + 极简 Docker 封装 |
| [M16 共用体验与验收准备](../milestones/M16_RELEASE_ACCEPTANCE.md) | **开发及补充复核收尾，候选待统一执行** | 设备恢复、性能诊断、六端（含 HarmonyOS NEXT）打包审计、CI 与玩家指南；最终候选尚未冻结 |
| [M17 OHOS 可行性](../milestones/M17_OHOS_FEASIBILITY.md) | **平台隔离通过，未签名 HAP 打包审计已接入** | 实际目标及依赖、失败步骤、离线探针与原生接入条件；已支持 `ohos` 未签名 HAP 与审计 |
| [PACKAGE_TUI.md](PACKAGE_TUI.md) | **现行 · 入口** | 六端纯 Rust shell 打包控制台：`tools/package_tui.py` 薄外观 + `tools/package/tui/` 10 模块，支持 `release-six`、`--matrix`、`--platforms`、`--reuse-latest` |
| [PACKAGING.md](PACKAGING.md) | **现行 · 交付** | 全平台打包指南：Windows 流式 ZIP / `render_nsis.py` NSIS、Android 正式签名 APK、iOS Metal 壳与注入、HarmonyOS NEXT 未签名 HAP、Linux-CI Docker 与 macOS-CI `.app.zip` |
| [IOS_PRIVATE_BUILD.md](IOS_PRIVATE_BUILD.md) | **现行 · iOS** | iOS 未签名 shell IPA：`ios-shell-unsigned.yml` CI 构建、流式 Data 注入、Sideloadly 重签与 7 天重签边界 |
| [ASSETS.md](ASSETS.md) | 现行 · 规范 | 素材导出与封包规范：`wolf-cli assets`、媒体清单校验与数据库资源提取 |
| [PROJECT_ASSETS.md](PROJECT_ASSETS.md) | 现行 · 资产 | 仓库资产盘点：发布后清理记录、保留资产与证据链清单 |

## 产物与交付路径

全部六端、CLI 与清单产物统一落盘于被 `.gitignore` 屏蔽的顶层目录 `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`（原生宿主与封装源码统一位于 `platforms/{android,harmony,ios,linux,macos}/`）：

- **Windows 单文件便携包 / 安装器**：`dist/<version>/windows/`（`tools/package-shell.sh` + `tools/package/render_nsis.py`，流式 ZIP 且 `media.pak` 使用 `ZIP_STORED`，可选 `--nsis` 生成 `ImoutoLife-<version>-shell-windows-amd64-setup.exe`）。
- **Android 正式签名安装包**：`dist/<version>/android/ImoutoLife-<version>-shell-android-arm64.apk`（`tools/package-shell-android.sh`，仅支持 `:app:assembleRelease` 正式签名并经 `apksigner` SHA-256 校验；`media.pak` 通过 `noCompress += listOf("pak")` 留在 APK 内零拷贝直读）。
- **iOS Metal 壳 IPA**：CI 工作流 `.github/workflows/ios-shell-unsigned.yml` 仅产出内部构建中间产物（engine-only IPA，**禁止**上传到 GitHub Release 或任何面向用户的发布资产）；下载至 `work/out/ios-actions/` 后经 `tools/package/ios_inject_data.py`（流式注入，`media.pak` `ZIP_STORED`）生成可重签 full IPA，输出于 `dist/<version>/ios/`。`tools/release_audit.py` 覆盖 `ImoutoLife-*-shell-ios-arm64-unsigned-full*.ipa` 校验。
- **HarmonyOS NEXT 未签名 HAP**：`dist/<version>/ohos/ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap`（`tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist`），经 `tools/release_audit.py --platform ohos-shell --ohos-hap <path>` 与 `artifact_verify.verify_ohos_hap` 审计。
- **Linux x86_64（Actions + Docker）**：`.github/workflows/linux-shell-build.yml` 编译 GTK-free 二进制（不上传 Data），经 `tools/package/linux_actions.py` 在本地 `tools/package/linux-packager/` 极简 Docker 容器封装 `AppImage` + `tar.gz` 至 `dist/<version>/linux/`（原生入口 `tools/package-shell-linux.sh`）。
- **macOS arm64（Actions + 本地离线 `.app.zip`）**：`.github/workflows/macos-shell-build.yml` 编译 arm64 二进制（不上传 Data），经 `tools/package/macos_actions.py` 本地离线组装 `ImoutoLife.app`、审计并打包 unsigned `.app.zip` 至 `dist/<version>/macos/`（原生入口 `tools/package-shell-macos.sh`）。
- **诊断 CLI 与候选清单**：`dist/<version>/cli/` 与 `dist/<version>/manifests/`。
- 所有 IPA、APK、HAP、ZIP、DMG、AppImage、签名私钥与注入后的 Data 均不提交仓库。
