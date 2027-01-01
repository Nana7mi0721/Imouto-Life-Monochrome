<div align="center">

# Imouto! Life ～単色～ — 数据级游戏重构运行时

[English](README_EN.md) | [简体中文](README.md)

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-orange.svg" alt="Language"></a>
  <a href="https://wgpu.rs/"><img src="https://img.shields.io/badge/Frontend-Pure%20Rust%20wolf--shell%20(wgpu)-blue.svg" alt="Frontend"></a>
  <a href="#"><img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS%20%7C%20HarmonyOS%20NEXT-brightgreen.svg" alt="Platform"></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Release-v0.1.5-blueviolet.svg" alt="Version"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Workspace-0.2.0-informational.svg" alt="Workspace"></a>
</p>

《妹！生活 ～単色～》（いぬすく 2019，WOLF RPG Editor，zh-CN 汉化 2.03）的高性能现代化跨平台重构工程。

基于 **纯 Rust 字节码解释器** 与 **纯 Rust `wolf-shell`（`wgpu` + `winit`）跨平台宿主壳**，实现对原版底层逻辑与音画行为的高保真还原（标题界面像素一致度实测 **99.779%**），同时提供无级缩放、Windows / macOS / Linux（含 SteamOS / Steam Deck）/ Android / iOS / HarmonyOS NEXT 六端原生支持及多语言流式本地化能力。

> **当前状态（2027-01-01）**：GitHub Releases 最新已发布正式版仍为 **v0.1.5**；
> `master` 主干 Workspace 版本为 **0.2.0**（基线 `a65a12a`，尚未公开发布），已完成六端适配、
> 多端安全与稳定性加固、CI **7/7** 门禁及 Windows 一机六端打包闭环（`release-six` + `tools/package/tui/` 模块化）。
> 原 Godot 4.7.2 / `wolf-gdext` 前端及脚本已归档至本地忽略目录
> `work/backup/godot-legacy-c98fc04/`（SHA-256 校验 100%）。

</div>

---

## 📑 目录

- [✨ 核心特性](#-核心特性)
- [🎮 玩家下载与安装指南](#-玩家下载与安装指南)
- [🛠️ 开发者源码构建](#️-开发者源码构建)
- [🏛️ 系统架构](#️-系统架构)
- [📦 发布与打包脚本](#-发布与打包脚本)
- [📚 文档与导航中心](#-文档与导航中心)
- [🤝 参与贡献](#-参与贡献)
- [📄 免责与版权说明](#-免责与版权说明)

---

## ✨ 核心特性

- **🖥️ 纯 Rust 全平台原生支持（6 端）**
  - **Windows (x64)**：原生 `wgpu` 渲染宿主 + 静默启动外壳 `wolf-launcher`（`PerMonitorV2` DPI 感知），支持 `rfd` 原生文件对话框与 `gilrs` 手柄，提供便携 ZIP 与可选 NSIS 安装程序。
  - **macOS (Apple Silicon)**：原生 arm64 `.app` / DMG 打包入口与 `macos-ci`（Actions → 离线 `.app.zip`），`wgpu`（Metal 后端）窗口、系统文件对话框（`rfd`）、`Cmd+Ctrl+F` / `Cmd+H/M/W/Q` / `Cmd+,` 快捷键与手柄支持（`gilrs`）。
  - **Linux / SteamOS / Steam Deck (x86_64)**：`wgpu` 原生窗口，GTK-free `rfd`（仅启用 `xdg-portal`，避免与 SteamOS/AppImage 冲突）、`GAMESCOPE_REFRESH_RATE` 解析及 `gilrs` 手柄支持，并提供 `linux-ci`（Actions → Docker 封装 AppImage / `tar.gz`）。
  - **Android (arm64-v8a)**：`platforms/android/` 薄 Gradle 宿主（`GameActivity` + `shortEdges` 刘海屏主题）链接 `wolf-shell` 动态库，仅构建正式签名 Release APK（`:app:assembleRelease`）。
  - **iOS (arm64)**：`platforms/ios/`（XcodeGen + ObjC 薄宿主）链接 `wolf-shell` 静态库直连 Metal，已开启「文件」App 与 Finder 文件共享备份（`UIFileSharingEnabled` / `LSSupportsOpeningDocumentsInPlace`）。
  - **HarmonyOS NEXT (arm64)**：`platforms/harmony/`（ArkTS Stage 模型 + `XComponent` / GLES + `OHAudio` + `OH_NativeVSync` + `DocumentViewPicker` + `librawfile.z.so` 首次启动原子暂存），双横屏锁 `auto_rotation_landscape`，产出未签名 HAP。
- **🎨 高保真渲染与安全边界**
  - 摆脱原版固定的 1024×576 分辨率束缚，支持任意窗口长宽比的无级平滑缩放与无边框全屏。
  - 精确还原原版渲染层级、Alpha 混合公式与文字排版（标题界面像素完全一致度达 **99.779%**）。
  - 严格 `unsafe` 边界：`wolf-format`、`wolf-vm`、`wolf-save`、`wolf-game`、`wolf-render`、`wolf-audio` 全部 6 个核心 crate 强制 `#![forbid(unsafe_code)]`（音频使用无锁安全 SPSC 环形缓冲），`wolf-shell` 强制 `#![deny(unsafe_code)]`（`platform_dialog.rs` 与 `gamepad.rs` 零 `unsafe`）。
- **🎮 统一交互体验**
  - **全端长按快进**：对话与转场均支持长按快进（移动端单指长按、桌面端鼠标左键长按 0.38s 触发）。
  - **移动端智能返回**：上下文感知单指双击返回（仅在非对话/非转场/非选项/非根标题菜单/非叠加界面下生效）与双指轻点取消。
  - **桌面手柄支持**：Windows / macOS / Linux（SteamOS / Steam Deck）通过 `gilrs` 驱动，内置 `1024×576` 右摇杆虚拟准星（`rfd`/`gilrs` 仅限桌面端依赖，零泄漏至 Android / iOS / OHOS）。
- **💾 原版存档无缝互通**
  - 完美兼容原版 `.sav` 二进制存档与 vardb 字典，支持双向无损读取、原子写入、`.prev` 备份及 ZIP 整包/单文件导入导出。
- **🌐 现代化多语言与 Mod 扩展**
  - 内置基于 TSV 的本地化流式替换管线，支持中、日、英等多语言快速切换（通过 `wolf-cli --translation` / `--mod` 加载）。
  - 支持记录级二进制数据补丁与音频素材热覆盖，无需重新封包即可加载社区 Mod。
- **🔍 实时调试与前端快捷键**
  - **`wolf-shell` 前端**：`F2` 快速设置（含画面缩放）、`L` 对话历史（Backlog）、`H` 隐藏 UI、`F4` 循环切换窗口尺寸（100% → 能放下的整数倍 → 无边框全屏 → 100%）、`F5` 帧率档位、`F8` 标题栏统计、`F11` / `Alt+Enter` 切换全屏并恢复原窗口。
  - **`wolf-cli play` 调试器**：`F2` 统计看板、`F3` 运行时 Inspector、`F4` 消息历史、`F9` 缩放、`F11` 全屏。

---

## 🎮 玩家下载与安装指南

### 1. 获取发行包

> **📖 玩家操作指南**：多端安装、键鼠/触控/长按快进/智能返回手势、手柄虚拟准星、原版 `.sav` 与 ZIP 跨端导入导出、iOS「文件」App 备份与常见问题排查，请查阅 **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**。

请前往 [Releases 页面](https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases) 按平台下载已发布版本。当前最新已发布正式版标签为 `v0.1.5`；使用 `master` 主干（Workspace `0.2.0`，尚未公开发布）纯 Rust `wolf-shell` 架构打包的产物采用 `ImoutoLife-<version>-shell-*` 命名：

- **Windows (x64)**：便携包 `ImoutoLife-<version>-shell-windows-amd64.zip` 与可选安装器 `ImoutoLife-<version>-shell-windows-amd64-setup.exe`。
- **macOS (Apple Silicon)**：`ImoutoLife-<version>-shell-macos-arm64-unsigned.app.zip`（`macos-ci` 离线候选包）或原生 DMG。
- **Linux / SteamOS (x86_64)**：`ImoutoLife-<version>-shell-linux-x86_64.AppImage` 与 `ImoutoLife-<version>-shell-linux-x86_64.tar.gz`。
- **Android (arm64-v8a)**：正式签名 Release 包 `ImoutoLife-<version>-shell-android-arm64.apk`（需 API 26 / Android 8.0+，不提供 debug 发布包）。
- **iOS (arm64)**：已注入完整游戏数据与中文字体的完整包 `ImoutoLife-<version>-shell-ios-arm64-full.ipa`，需通过 Sideloadly / AltStore 等工具使用个人 Apple ID 重签名后安装（参见 [docs/release/IOS_PRIVATE_BUILD.md](docs/release/IOS_PRIVATE_BUILD.md)）。
- **HarmonyOS NEXT (arm64)**：未签名完整包 `ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap`（含裁剪 `media.pak` 与 `rawfile` 首次启动暂存，安装前需按本地/调试签名流程签名）。
  - Release 资产校验和见同页 `SHA256SUMS.txt`；engine-only 构建中间产物不会挂到 Release。

上述 `0.2.0` 六端候选格式已在主干打通构建与审计闭环，尚未上传至 GitHub Releases；公开发布包仍以实际 Release 页面（当前最新 `v0.1.5`）为准。安装、卸载与保留存档的方法见 [玩家指南](PLAYER_GUIDE.md)。

> **Android 签名提示**：`0.1.3`、`0.1.4` 与 `0.1.5` 共用同一正式 release 证书，可相互覆盖升级；从 `0.1.2` 或更早版本升级前请先备份存档并卸载旧版。

### 2. 游戏数据

官方发行包已包含运行所需的发行 `Data/`、`media.pak`（`WOLFDLT1` v2 无损媒体包）与干净 `System.sav`，安装后即可游玩。从源码构建运行 `wolf-shell` 或 `wolf-cli` 时，需将合法获取的原版游戏解包数据放到 `work/Data`（已被 gitignore）。

---

## 🛠️ 开发者源码构建

### 环境要求

- **操作系统**：Windows 10/11、macOS 或 Linux（Linux 无需安装 `libgtk-3-dev`，仅需 `libasound2-dev libudev-dev pkg-config`）
- **Rust 工具链**：Stable（按 [rust-toolchain.toml](rust-toolchain.toml) 推荐版本，`rust-version = "1.87"`）
- **本地测试数据**：将解包后的原始游戏数据放置于 `work/Data`（已被 gitignore）
- **移动端可选工具**：Android 需 NDK / JDK / Gradle；iOS 宿主工程生成需 macOS + Xcode + XcodeGen；HarmonyOS NEXT 需 Command Line Tools（`ohos` SDK / `hvigor`）与 `aarch64-unknown-linux-ohos` target

### 1. 载入环境配置

推荐使用 Git-Bash（Windows）或标准 shell 执行开发命令：

```bash
# 自动定位项目根目录并加载工具链与环境路径
source tools/env.sh
```

PowerShell 用户可执行：

```powershell
. tools\env.ps1
```

### 2. 编译、测试与校验

```bash
# 1. 编译全工作区（9 个 crate）
cargo build -q --workspace

# 2. 执行离线单元测试（缺数据时自动跳过需数据用例）
cargo test -q --workspace

# 3. 检查 wolf-shell 全目标（桌面端验证）
cargo check -p wolf-shell --all-targets

# 4. 若已安装 iOS target，可做静态交叉检查
cargo check --target aarch64-apple-ios -p wolf-shell --lib

# 5. 结合本地真实数据做回归测试（必须使用绝对路径；按 crate 逐个跑）
WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>

# 6. 数据一致性基线校验
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
```

> **为什么第 5 步按 crate 跑**：`cargo test` 以各 crate 根为工作目录，相对数据路径会被解析到 crate 目录从而**静默跳过**需数据用例（假全绿）。真实数据下部分 crate（如 `-p wolf-game`）仍有已知的姊妹作期望值/事件语义差异用例失败（见 [AGENTS.md](AGENTS.md) §2），不是缺陷。

### 3. 运行纯 Rust `wolf-shell` 前端

```bash
cargo run -p wolf-shell -- --data-root="$PWD/work/Data"
```

---

## 🏛️ 系统架构

仓库采用分层解耦的 **9-crate Cargo Workspace** 纯 Rust 架构，所有平台共享同一 `wolf-shell` 核心宿主与 `platform/` 编译期单态化平台抽象层：

```mermaid
graph TD
    Data[("原版游戏数据\nwork/Data")] --> Format["wolf-format\n(格式解码/解密)"]
    Format --> Save["wolf-save\n(.sav 编解码)"]
    Format --> VM["wolf-vm\n(字节码虚拟机)"]
    Save <--> VM
    VM --> Game["wolf-game\n(游戏层状态机/UI/日程)"]
    Game --> Audio["wolf-audio\n(无锁安全混音/音效)"]
    Game --> Render["wolf-render\n(离屏/wgpu/文字)"]
    Game --> CLI["wolf-cli\n(命令行/验证/回放)"]
    Game --> Shell["wolf-shell\n(winit/wgpu 跨平台壳 + platform/)"]
    Launcher["wolf-launcher\n(Windows 静默启动器)"] --> Shell
    Shell --> AndroidHost["platforms/android/\n(Gradle GameActivity)"]
    Shell --> IosHost["platforms/ios/\n(XcodeGen ObjC Metal)"]
    Shell --> HarmonyHost["platforms/harmony/\n(ArkTS Stage XComponent)"]
```

### Workspace 模块划分（9 个 Crate）

| 模块 | 目录 | 核心职责 |
|---|---|---|
| `wolf-format` | `crates/wolf-format` | WOLF 引擎数据规范：Game.dat、CommonEvent、Database、mps 地图、DXArchive VER6 格式解密 |
| `wolf-save` | `crates/wolf-save` | `.sav` 存档文件读写、校验与 vardb 运行时持久化（`#![forbid(unsafe_code)]`） |
| `wolf-vm` | `crates/wolf-vm` | 字节码解释执行、系统/通用变量寻址与并发调度 |
| `wolf-render` | `crates/wolf-render` | 渲染管线、字符栅格化、材质 Quad 缓存与 wgpu 呈现（`#![forbid(unsafe_code)]`） |
| `wolf-audio` | `crates/wolf-audio` | BGM / BGS / SE 混音、无锁安全 SPSC 环形缓冲与零分配语音回收（`#![forbid(unsafe_code)]`） |
| `wolf-game` | `crates/wolf-game` | 游戏业务层：状态流转、日程推进、HUD 绘制、相册、设置与事件交互 |
| `wolf-cli` | `crates/wolf-cli` | 独立 CLI 工具集：`verify`、`precompile`、`play`、严格参数校验与 `--allow-bad-checksum` |
| `wolf-launcher` | `crates/wolf-launcher` | Windows 平台静默启动外壳（符号链接/重解析点防护、参数白名单、`PerMonitorV2` DPI 清单） |
| `wolf-shell` | `crates/wolf-shell` | 纯 Rust 跨平台宿主壳（`#![deny(unsafe_code)]`）：`platform/` 抽象层（`desktop`/`windows`/`macos`/`linux`/`mobile`/`android`/`ios`/`harmony`）、`rfd`/`gilrs` 桌面集成、输入/触控/Overlay/黑匣子日志 |

原生宿主与平台封装目录（统一收归至 [`platforms/`](platforms/README.md)，非 Cargo crate）：
- `platforms/android/`：Gradle 工程（`GameActivity`、`shortEdges` 刘海屏主题、正式签名 release APK，详见 [platforms/android/README.md](platforms/android/README.md)）。
- `platforms/ios/`：XcodeGen + ObjC 薄宿主工程（链接 `wolf-shell` staticlib，契约见 [docs/IOS_METAL_SHELL.md](docs/IOS_METAL_SHELL.md)；禁止提交 `.xcodeproj`）。
- `platforms/harmony/`：HarmonyOS NEXT ArkTS Stage 薄宿主工程（`XComponent` / GLES、`OHAudio`、`OH_NativeVSync`、`DocumentViewPicker`、`auto_rotation_landscape`，详见 [platforms/harmony/README.md](platforms/harmony/README.md)）。
- `platforms/linux/` / `platforms/macos/`：Linux AppImage 封装（`AppRun` / `ImoutoLife.desktop`）与 macOS `.app` Bundle 模板（`Info.plist`）。

---

## 📦 发布与打包脚本

详细打包参数与发布标准请查阅 [docs/release/PACKAGING.md](docs/release/PACKAGING.md) 与 [docs/release/PACKAGE_TUI.md](docs/release/PACKAGE_TUI.md)：

- **Windows 纯 Rust 发行包**：
  ```bash
  bash tools/package-shell.sh
  ```
  生成便携 ZIP（及可选 NSIS 安装程序）与 `SHA256SUMS.txt` 于统一产物目录 `dist/<version>/windows/`（全部六端产物统一落盘于被 `.gitignore` 屏蔽的 `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`）。
- **Android 正式签名 APK（Release-only）**：
  ```bash
  bash tools/package-shell-android.sh
  ```
  自动完成 ARM64 交叉编译、资源暂存、`:app:assembleRelease` 与正式签名校验（拒绝 `--debug`）。
- **iOS 无签名 IPA**：
  ```bash
  bash tools/package-shell-ios.sh                                    # macOS：构建 engine-only IPA
  python tools/package/ios_inject_data.py <engine-only.ipa> <Data>   # 跨平台：注入 Data 生成 full IPA
  ```
  Windows 上可通过 GitHub Actions（[.github/workflows/ios-shell-unsigned.yml](.github/workflows/ios-shell-unsigned.yml)）构建 engine-only IPA，再本地注入 Data 生成 full IPA。发行只提供已注入 Data 的 **full IPA**；engine-only IPA 属构建中间产物，禁止上传 Release 或任何面向用户的资产。
- **HarmonyOS NEXT 未签名 HAP**：
  ```bash
  bash tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist
  ```
  自动暂存 `rawfile/wolf_data/`（含裁剪 `media.pak`）、交叉编译 `libwolf_shell.so` 并调用 `hvigorw` 产出 `ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap` 与 `SHA256SUMS.txt`。
- **六端统一打包控制台（`tools/package/tui/`）**：
  ```bash
  python tools/package_tui.py --list                            # 列出全部 profile 与宏
  python tools/package_tui.py --matrix                          # 输出六端就绪度与产物矩阵
  python tools/package_tui.py --profile release-six --dry-run   # 演练 Windows 一机六端
  python tools/package_tui.py --profile release --dry-run       # 演练三端宏 (windows+android+ios)
  python tools/package_tui.py --profile linux-ci                # Actions 编译 + Docker 封装 AppImage/tar.gz
  python tools/package_tui.py --profile macos-ci                # Actions 编译 + 本地离线 .app.zip
  ```
  支持的单项 profile：`windows`、`android`、`ohos`（别名 `harmony`）、`ios`、`linux-ci`、`macos-ci`、`macos`、`linux`、`ios-inject`、`media-stage`、`cli`；宏：`release-six`、`release`、`release-four`、`release-all`、`all`、`verify`；无参数运行进入交互菜单。

---

## 📚 文档与导航中心

- **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**：统一玩家操作指南（安装、键鼠/触控/长按快进/智能返回/手柄虚拟准星、存档导入导出、iOS 文件共享备份与故障排查）。
- **[docs/README.md](docs/README.md)**：全量文档地图（现行事实、审计记录与历史归档）。
- **[docs/IOS_METAL_SHELL.md](docs/IOS_METAL_SHELL.md)**：iOS 纯 Rust Metal 薄宿主契约。
- **[CONTRIBUTING.md](CONTRIBUTING.md)**：开发者贡献指引与代码协作准则。
- **[AGENTS.md](AGENTS.md)**：自动化开发与多代理协同契约。
- **[CHANGELOG.md](CHANGELOG.md)**：版本演进与发布历史。
- **[tools/README.md](tools/README.md)**：自动化构建、测试与逆向工具手册。
- **docs/plans/、docs/reviews/、docs/research/**：规划、审查与调研材料（**本地工作区**，已被 `.gitignore` 屏蔽，不随仓库分发；结论留档在 [docs/milestones/](docs/milestones) 与 [docs/HANDOFF_PROGRESS.md](docs/HANDOFF_PROGRESS.md)）。
- **[docs/engine/ENGINE_BEHAVIOR.md](docs/engine/ENGINE_BEHAVIOR.md)**：WOLF 引擎底层行为与事件契约。

---

## 🤝 参与贡献

欢迎提出 Issue 或 Pull Request！在开始之前：
1. 请阅读 [CONTRIBUTING.md](CONTRIBUTING.md) 了解代码规范与分支协作准则。
2. 提交前按 [CONTRIBUTING.md §4](CONTRIBUTING.md) 跑完验证闸门（fmt / clippy / 测试 / `wolf-shell` 检查 / `wolf-cli verify` / `package_tui --dry-run` / `release_audit`）。
3. 遵循代码与素材严格隔离原则，切勿提交任何原始受限商业素材或签名密钥。

---

## 📄 免责与版权说明

原作游戏版权、商标及衍生资产说明详见 [DISCLAIMER.md](DISCLAIMER.md)。
