# 前端与跨平台宿主架构（docs/frontend）

本目录包含纯 Rust `wolf-shell` 原生跨平台前端架构、平台适配层设计与测试探针文档。

> **历史前端归档**：原 Godot 4.7.2 / `wolf-gdext` 前端代码与文档（`GODOT_MIGRATION.md`、`GODOT_DEBUGGING.md`、`build-godot*.sh`、`smoke-godot.sh`、`parity-godot.sh` 等）已于 Wave 1（`b8a6592`）从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。

## 文档清单

| 文档 | 状态 | 核心内容 |
|---|---|---|
| [rust_shell_rfc.md](rust_shell_rfc.md) | **现行 · 架构** | 纯 Rust `wolf-shell` 9-crate 架构 RFC：`wgpu` 渲染、流式音频、Windows/Android/iOS 单体宿主与性能基线 |
| [../IOS_METAL_SHELL.md](../IOS_METAL_SHELL.md) | **现行 · iOS** | iOS Metal 壳宿主契约：`platforms/ios/` XcodeGen 薄宿主、`wolf_shell_ios_main()` 入口、ProMotion `CADisplayLink` 帧率控制 |
| [../../platforms/README.md](../../platforms/README.md) | **现行 · 宿主总览** | 六端原生宿主与平台封装目录索引（`platforms/{android,harmony,ios,linux,macos}/`） |
| [MCP_AUDIT_PROBE.md](MCP_AUDIT_PROBE.md) | 历史参考 | 早期 Godot 阶段 MCP 运行时只读审计探针记录 |

## 平台适配层（`crates/wolf-shell/src/platform/`）

9-crate 纯 Rust workspace（`wolf-format`、`wolf-save`、`wolf-vm`、`wolf-render`、`wolf-audio`、`wolf-game`、`wolf-cli`、`wolf-launcher`、`wolf-shell`）通过统一平台层隔离操作系统差异：

- `desktop.rs` / `windows.rs` / `macos.rs` / `linux.rs`：桌面端文件对话框使用 `rfd`（Linux 走 `xdg-portal`，不依赖 `gtk3`），手柄支持使用 `gilrs`（Windows / macOS / Linux Steam Deck）。
- `mobile.rs` / `android.rs` / `ios.rs`：移动端**零 `rfd` / 零 `gilrs` 依赖**，文件选择与系统能力通过各自原生宿主（Kotlin `GameActivity` / ObjC `UIKit`）桥接。

## 快速构建与验证

- Windows 构建与基准：`cargo build --profile release-dist -p wolf-shell --features windows-subsystem`、`python tools/bench-shell.py`
- Android 原生库构建：`bash tools/build-shell-android.sh --profile release-dist`
- iOS 静态库构建（macOS）：`bash tools/build-shell-ios.sh --profile release-dist`
- 三端打包入口：`tools/package-shell.sh`、`tools/package-shell-android.sh`、`tools/package-shell-ios.sh`（统一控制台见 [../release/PACKAGE_TUI.md](../release/PACKAGE_TUI.md)）
