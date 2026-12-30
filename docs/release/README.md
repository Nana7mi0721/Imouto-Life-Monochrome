# 发布流水线与资产管理（docs/release）

本目录包含现行 Windows、Android、iOS 打包流程、资源封包规范、仓库资产台账及五端发行准备任务。

> **历史 Godot 流水线归档**：原 Godot 4.7.2 / `wolf-gdext` 打包文档与脚本（`GODOT_TEMPLATE.md`、`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`ios-unsigned.yml` 等）已从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。

## 文档清单

| 文档 | 状态 | 核心内容 |
|---|---|---|
| [MULTIPLATFORM_RELEASE_TASKS.md](MULTIPLATFORM_RELEASE_TASKS.md) | **M12–M16 开发与既有复核收尾，M17 预研形成结论** | M12–M17 任务依赖、各端改动范围、候选包验证与实机证据表 |
| [COMBINED_ACCEPTANCE.md](COMBINED_ACCEPTANCE.md) | **统一准备，真实候选未冻结** | 同批来源、各端缺件与主机条件、集中构建和整体验收顺序 |
| [M14 macOS 专题](../milestones/M14_MACOS_APP_DMG.md) | **开发检查与代码复审通过** | 原生 arm64 应用、DMG、桌面行为和审计，真实构建与验收待恢复 |
| [M15 Linux 与 SteamOS 专题](../milestones/M15_LINUX_STEAMOS.md) | **开发检查及独立最终复核通过** | AppImage、便携包、掌机输入与 XDG 路径，Linux 原生检查与平台验收待测 |
| [M16 共用体验与验收准备](../milestones/M16_RELEASE_ACCEPTANCE.md) | **开发及补充复核收尾，候选待统一执行** | 设备恢复、性能诊断、五端打包审计、CI 与玩家指南；最终候选尚未冻结 |
| [M17 OHOS 可行性](../milestones/M17_OHOS_FEASIBILITY.md) | **平台隔离通过，完整宿主暂缓** | 实际目标及依赖、失败步骤、离线探针与原生接入条件，未交付 HAP |
| [PACKAGE_TUI.md](PACKAGE_TUI.md) | **现行 · 入口** | 三端纯 Rust shell 打包控制台（TUI/CLI）：`windows` / `android` / `ios` / `ios-inject` / `cli` 与 `release` 宏 |
| [PACKAGING.md](PACKAGING.md) | **现行 · 交付** | 全平台打包指南：Windows 流式 ZIP / 可选 NSIS、Android 纯 release 正式签名 APK、iOS Metal 壳与 Data 注入 |
| [IOS_PRIVATE_BUILD.md](IOS_PRIVATE_BUILD.md) | **现行 · iOS** | iOS 未签名 shell IPA：`ios-shell-unsigned.yml` CI 构建、流式 Data 注入、Sideloadly 重签与 7 天重签边界 |
| [ASSETS.md](ASSETS.md) | 现行 · 规范 | 素材导出与封包规范：`wolf-cli assets`、媒体清单校验与数据库资源提取 |
| [PROJECT_ASSETS.md](PROJECT_ASSETS.md) | 现行 · 资产 | 仓库资产盘点：发布后清理记录、保留资产与证据链清单 |

## 产物与交付路径

- **Windows 单文件便携包 / 安装器**：`work/out/dist/shell/<version>/`（`tools/package-shell.sh`，流式 ZIP 且 `media.pak` 使用 `ZIP_STORED`，可选 `--nsis` 生成 `ImoutoLife-<version>-shell-windows-amd64-setup.exe`）。
- **Android 正式签名安装包**：`work/out/dist/shell-android/<version>/ImoutoLife-<version>-shell-android-arm64.apk`（`tools/package-shell-android.sh`，仅支持 `:app:assembleRelease` 正式签名并经 `apksigner` SHA-256 校验；`media.pak` 通过 `noCompress += listOf("pak")` 留在 APK 内零拷贝直读）。
- **iOS Metal 壳 IPA**：CI 工作流 `.github/workflows/ios-shell-unsigned.yml` 仅产出内部构建中间产物（engine-only IPA，**禁止**上传到 GitHub Release 或任何面向用户的发布资产）；下载至 `work/out/ios-actions/` 后经 `tools/package/ios_inject_data.py`（流式注入，`media.pak` `ZIP_STORED`）生成可重签 full IPA，输出于 `work/out/dist/shell-ios/<version>/`。`tools/release_audit.py` 覆盖 `ImoutoLife-*-shell-ios-arm64-unsigned-full*.ipa` 校验。
- 所有 IPA、APK、ZIP、签名私钥与注入后的 Data 均不提交仓库。
