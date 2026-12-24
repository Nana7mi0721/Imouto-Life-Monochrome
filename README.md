<div align="center">

# Imouto! Life ～単色～ — 数据级游戏重构运行时

[English](README_EN.md) | [简体中文](README.md)

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-orange.svg" alt="Language"></a>
  <a href="https://godotengine.org/"><img src="https://img.shields.io/badge/Frontend-Godot%204.7.2-blue.svg" alt="Frontend"></a>
  <a href="#"><img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Android%20%7C%20iOS-brightgreen.svg" alt="Platform"></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Release-v0.1.5-blueviolet.svg" alt="Version"></a>
</p>

《妹！生活 ～単色～》（いぬすく 2019，WOLF RPG Editor，zh-CN 汉化 2.03）的高性能现代化跨平台重构工程。

基于 **Rust 核心字节码解释器** 与 **Godot 4 GDExtension 混合架构**，实现对原版底层逻辑与音画行为的高保真还原（标题界面像素一致度实测 **99.779%**），同时提供高分辨率无级缩放、跨平台三端原生运行、Mod 补丁扩展及多语言流式本地化能力。

> **当前状态（2026-12-24）**：最新正式版为 **v0.1.5**（性能与稳定性版本：图集与内存优化、
> 三端包体瘦身、存读档与触控修复及全链路安全加固已合入）。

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

- **🖥️ 跨平台三端原生支持**
  - **Windows**：原生 Windows 64位独立启动器，提供一键式 NSIS 安装程序与解压即玩的便携 ZIP。
  - **Android**：针对 ARM64 深度优化，适配移动端触控点击、长按手势与虚拟交互边界。
  - **iOS**：提供 macOS CI 定制模板与无签名 IPA 构建链路，Data 可在发布前注入。
- **🎨 突破限制的高保真渲染**
  - 摆脱原版固定的 1024×576 分辨率束缚，支持任意窗口长宽比的无级平滑缩放与全屏抗撕裂渲染。
  - 精确还原原版渲染层级、Alpha 混合公式与文字排版（标题界面像素完全一致度达 **99.779%**）。
- **💾 原版存档无缝互通**
  - 完美兼容原版 `.sav` 二进制存档与 vardb 字典，支持双向无损读取、校验与回写。
- **🌐 现代化多语言与 Mod 扩展**
  - 内置基于 TSV 的本地化流式替换管线，支持中、日、英等多语言快速切换。
  - 支持记录级二进制数据补丁与音频素材热覆盖，无需重新封包即可加载社区 Mod。
- **🔍 实时调试与性能观测**
  - **Godot 前端**：`F2` 打开快速设置面板、`L` 打开对话历史（Backlog）、`H` 隐藏 UI、`F4` 循环切换显示缩放。
  - **Rust CLI 模拟器**（`wolf-cli play`）：`F2` 统计看板（核心数值流转与事件达成进度）、`F3` 运行时 Inspector（图片层 / 事件状态机 / 执行堆栈）、`F4` 消息历史回顾（Message Log）、`F9` 缩放、`F11` 全屏。

---

## 🎮 玩家下载与安装指南

### 1. 获取发行包

> **📖 玩家操作指南**：三端安装、键鼠/触控快捷键与手势、手柄键位（**手柄适配当前为试验性功能**）、原版 `.sav` 与 ZIP 跨端导入导出、切后台恢复与常见问题排查，请查阅 **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**。

请前往 [Releases 页面](https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases)
按平台下载发行包。当前最新正式版为 `v0.1.5`，Windows、Android 与 iOS
三端均使用定制 Godot 4.7.2 导出模板与同一份 `standard-lossless`
（`WOLFDLT1` v2）无损媒体包。

> **Android 签名变更提醒**：`0.1.3`、`0.1.4` 与 `0.1.5` 使用同一 release 证书（可从
> `0.1.3` / `0.1.4` 直接覆盖升级），但与 `0.1.2` 及更早版本不兼容。从 `0.1.2` 或更早
> 版本升级前，请先备份存档、卸载旧版，再安装新版；直接覆盖会因签名不一致失败，
> 卸载会删除应用私有目录中的存档。

- **Windows 用户**：
  - 提供安装程序 `ImoutoLife-0.1.5-windows-amd64-setup.exe` 与便携压缩包
    `ImoutoLife-0.1.5-windows-amd64.zip`。
- **Android 用户**：
  - 提供正式签名 arm64 安装包 `ImoutoLife-0.1.5-android-arm64.apk`。
- **iOS 用户**：
  - 提供已注入完整游戏数据与中文字体的无签名完整包
    `ImoutoLife-0.1.5-ios-arm64-unsigned.ipa`（0.1.5 / build 105），需通过
    Sideloadly 等工具使用个人 Apple ID 重签名后安装（参见
    [docs/release/IOS_PRIVATE_BUILD.md](docs/release/IOS_PRIVATE_BUILD.md)）。
  - Release 资产校验和见同页 `SHA256SUMS.txt`；engine-only 构建中间产物不会挂到
    Release。

### 2. 游戏数据

Windows/Android/iOS 官方发行包已经包含运行所需的发行 `Data/`、媒体包与干净
`System.sav`，下载安装后即可开始游戏。只有从源码构建 CLI 调试版时，才需要将
合法获取的原版游戏解包数据放到 `work/Data` 或游戏目录同级位置。

---

## 🛠️ 开发者源码构建

### 环境要求

- **操作系统**：Windows 10/11 或 Linux
- **Rust 工具链**：Stable（按 [rust-toolchain.toml](rust-toolchain.toml) 推荐版本）
- **Godot 引擎**：[Godot 4.7.2-stable](https://godotengine.org/)
- **本地测试数据**：将解包后的原始游戏数据放置于 `work/Data`（此目录已被 gitignore）

### 1. 载入环境配置

推荐使用 Git-Bash 终端执行开发命令：

```bash
# 自动定位项目根目录并加载工具链与环境路径
source tools/env.sh
```

PowerShell 用户可执行：

```powershell
. tools\env.ps1
```

### 2. 编译与单元测试

```bash
# 1. 编译全工作区
cargo build -q --workspace

# 2. 执行基础单元测试（无游戏数据时自动跳过需数据用例）
cargo test -q --workspace

# 3. 结合本地真实数据做回归测试（必须使用绝对路径；按 crate 逐个跑）
WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q -p <crate-name>

# 4. 数据一致性基线校验
WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify
```

> **为什么第 3 步按 crate 跑**：`cargo test` 以各 crate 根为工作目录，相对数据路径会被
> 解析到 crate 目录从而**静默跳过**需数据用例（假全绿）。真实数据下部分 crate
> （如 `-p wolf-game`）仍有已知的姊妹作期望值/事件语义差异用例失败
> （见 [AGENTS.md](AGENTS.md) §2），不是缺陷。

### 3. Godot 前端协同运行

```bash
# 1. 编译 GDExtension 绑定库（产出 godot/bin/wolf_gdext.dll）
bash tools/build-godot.sh

# 2. 运行自动化 Headless 冒烟测试
bash tools/smoke-godot.sh

# 3. 运行 600~1800 帧长程像素与 VM 状态对齐回归
bash tools/parity-godot.sh

# 4. 启动 Godot 交互前端
"$GODOT_BIN" --path godot
```

---

## 🏛️ 系统架构

仓库采用分层解耦的 Cargo Workspace 多模块架构，前端渲染与视口捕获交由 Godot 驱动：

```mermaid
graph TD
    Data[("原版游戏数据\nwork/Data")] --> Format["wolf-format\n(格式解码/解密)"]
    Format --> Save["wolf-save\n(.sav 编解码)"]
    Format --> VM["wolf-vm\n(字节码虚拟机)"]
    Save <--> VM
    VM --> Game["wolf-game\n(游戏层状态机/UI/日程)"]
    Game --> Audio["wolf-audio\n(混音/音效)"]
    Game --> Render["wolf-render\n(离屏/文字)"]
    Game --> GDExt["wolf-gdext\n(GDExtension 桥接)"]
    Game --> CLI["wolf-cli\n(命令行/验证/回放)"]
    GDExt --> Godot["godot/\n(Godot 4 混合前端)"]
```

### Workspace 模块职责划分

| 模块 | 目录 | 核心职责 |
|---|---|---|
| `wolf-format` | `crates/wolf-format` | WOLF 引擎数据规范：Game.dat、CommonEvent、Database、mps 地图、DXArchive VER6 格式解密 |
| `wolf-save` | `crates/wolf-save` | `.sav` 存档文件读写、校验与 vardb 运行时持久化 |
| `wolf-vm` | `crates/wolf-vm` | 字节码解释执行、系统/通用变量寻址与并发调度 |
| `wolf-render` | `crates/wolf-render` | 软件离屏渲染、字符栅格化与材质 Quad 缓存 |
| `wolf-audio` | `crates/wolf-audio` | BGM / BGS / SE 音频混合与 SoundCmd 指令生命周期 |
| `wolf-game` | `crates/wolf-game` | 游戏业务层：状态流转、日程推进、HUD 绘制、相册、设置与事件交互 |
| `wolf-cli` | `crates/wolf-cli` | 独立 CLI 工具集：`verify` 校验、`precompile` 预编译、`play` 调试与捕获 |
| `wolf-launcher` | `crates/wolf-launcher` | Windows 平台静默启动外壳（转发参数并拉起运行时） |
| `wolf-gdext` | `crates/wolf-gdext` | Godot 4 C++ GDExtension 的 Rust 导出绑定（提供 `WolfGame` 节点） |
| `godot/` | `godot/` | Godot 4.7.2 场景工程：处理窗口视口适配、音视频输出、触控与输入分发 |

---

## 📦 发布与打包脚本

详细打包参数与发布标准请查阅 [docs/release/PACKAGING.md](docs/release/PACKAGING.md)：

- **Windows 发行包打包**：
  ```bash
  bash tools/package-godot.sh
  ```
  生成便携 ZIP 与 NSIS 安装程序于 `work/out/dist/` 目录下。
- **Android APK 打包**：
  ```bash
  bash tools/package-android.sh
  ```
  自动完成 ARM64 交叉编译、资源打包、Zipalign 对齐与 Release 签名。
- **iOS 未签名 IPA 构建**：
  ```bash
  bash tools/package-ios.sh --unsigned                      # macOS：导出 engine-only IPA
  bash tools/inject-ios-data.sh <engine-only.ipa> <Data>    # Windows 友好：注入 Data 生成 full IPA
  ```
  Windows 上可由 GitHub Actions 构建 engine-only IPA，再本地注入 Data 生成 full IPA
  （见 `tools/package_tui.py` 的 `ios` profile）。发行只提供已注入 Data 的 **full IPA**；
  engine-only IPA 属构建中间产物，禁止上传 Release 或任何面向用户的资产。
- **三端一键打包 TUI**：
  ```bash
  python tools/package_tui.py --list        # 列出全部 profile
  python tools/package_tui.py --profile all # cli / playable / godot / android / ios
  ```
  另有 `release`（godot+android+ios）、`windows-all`（playable+godot）两个宏；无参数
  运行进入交互菜单。TUI 自动探测模板、工具链与签名环境。

---

## 📚 文档与导航中心

- **[PLAYER_GUIDE.md](PLAYER_GUIDE.md)**：三端统一玩家操作指南（安装、键鼠/触控/手柄键位、存档导入导出与故障排查；手柄适配为试验性功能）。
- **[docs/README.md](docs/README.md)**：全量文档地图（现行事实、审计记录与历史归档）。
- **[CONTRIBUTING.md](CONTRIBUTING.md)**：开发者贡献指引与代码协作准则。
- **[AGENTS.md](AGENTS.md)**：自动化开发与多代理协同契约。
- **[CHANGELOG.md](CHANGELOG.md)**：版本演进与发布历史。
- **[tools/README.md](tools/README.md)**：自动化构建、测试与逆向工具手册。
- **docs/plans/、docs/reviews/、docs/research/**：规划、审查与调研材料（**本地工作区**，
  已被 `.gitignore` 屏蔽，不随仓库分发；结论留档在 [docs/milestones/](docs/milestones) 与
  [docs/HANDOFF_PROGRESS.md](docs/HANDOFF_PROGRESS.md)）。
- **[docs/engine/ENGINE_BEHAVIOR.md](docs/engine/ENGINE_BEHAVIOR.md)**：WOLF 引擎底层行为与事件契约。

---

## 🤝 参与贡献

欢迎提出 Issue 或 Pull Request！在开始之前：
1. 请阅读 [CONTRIBUTING.md](CONTRIBUTING.md) 了解代码规范与分支协作准则。
2. 提交前按 [CONTRIBUTING.md §4](CONTRIBUTING.md) 跑完验证闸门（fmt / clippy / 测试 /
   `wolf-cli verify` / `release_audit` / Godot 冒烟）。
3. 遵循代码与素材严格隔离原则，切勿提交任何原始受限商业素材。

---

## 📄 免责与版权说明

原作游戏版权、商标及衍生资产说明详见 [DISCLAIMER.md](DISCLAIMER.md)。
