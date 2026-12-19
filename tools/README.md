# 工具与自动化脚本索引（tools/）

本目录包含工程构建、自动化测试、打包发布及逆向审计所需的脚本与辅助工具。

## 1. 环境配置

| 脚本 | 说明 | 示例 |
|---|---|---|
| `env.sh` | Bash 环境变量初始化（自动定位项目根、添加 cargo/cmake/ffmpeg 路径） | `source tools/env.sh` |
| `env.ps1` | PowerShell 环境变量初始化 | `. tools/env.ps1` |
| `setpath.ps1` | 永久添加工具链路径至 Windows 用户 PATH | `powershell -File tools/setpath.ps1` |

## 2. 构建脚本

| 脚本 | 目标平台 | 说明 |
|---|---|---|
| `build-godot.sh` | Windows (x86_64) | 编译 `wolf-gdext` 为 `godot/bin/wolf_gdext.dll`（用于 Godot 前端） |
| `build-android.sh` | Android (aarch64) | 交叉编译 `wolf-gdext` 为 Android 动态库 |
| `media-raw`（`wolf-game` bin） | 任意宿主 | 用运行时同款 `image` 解码器批量输出 `WOLFRAW1` RGBA，供媒体打包器消除跨语言 JPEG IDCT 差异 |

## 3. 测试与验证

| 脚本 | 说明 | 适用场景 |
|---|---|---|
| `smoke-godot.sh` | Godot headless 冒烟测试（验证标题、按键、鼠标、读档等基础链路） | GDExtension 构建后常规快速回归 |
| `parity-godot.sh` | 长程与像素级对齐测试（600/1200/1800 帧状态及渲染比对） | 里程碑交付与渲染一致性验证 |
| `audit-godot.sh` | 自动化审计驱动脚本 | 执行特定用例的追踪与证据采集 |

## 4. 打包与发布

| 脚本 | 产出物 | 说明 |
|---|---|---|
| `package_tui.py` / `package_tui.bat` | 统一打包控制台 | 交互菜单与 `--profile` CLI，统一覆盖 Windows/Android/iOS：iOS `ios` profile 触发 GitHub Actions 下载定制模板与 engine-only IPA 后在本地注入 Data；写日志并校验产物；见 `docs/release/PACKAGE_TUI.md` |
| `package/ios_actions.py` | iOS Actions 引擎壳/模板下载器 | 仅用 Python 标准库触发/轮询 `ios-unsigned.yml`，校验并下载 engine-only IPA 与 aggressive iOS 模板 artifact；通过 `rayburst_downloader.py` 优先经本机 RayBurst（29100/29110）下载并自动回退 HTTP；供 TUI `ios` profile 调用 |
| `package/rayburst_downloader.py` | RayBurst/Aria2 本地下载器 | 管理本机 RayBurst 配置解析、受限权限保存、端口探测与产物下载，供 `ios_actions.py` 复用并保持兼容导出 |
| `package/env_probe.py` | 只读环境探测模块 | 提供 Android SDK/NDK、Godot、模板、Rust 目标、媒体 staging、Git/GitHub 与 Android 发布签名配置的只读探测，供 `package_tui.py` 调用 |
| `package/artifact_verify.py` | 产物验真与审计模块 | 提供发布产物清单、PE/ZIP 魔数、Low IL 检查、SHA-256 校验及 `release_audit.py` 调度，供 `package_tui.py` 调用 |
| `package/export_preset_template.py` | 导出预设临时补丁辅助 | 打包前按 `--version` 原子写入 `godot/export_presets.cfg` 的版本/构建号或定制模板路径，脚本退出时恢复原文件 |
| `package-godot.sh` | Windows 便携版 ZIP + NSIS 安装程序 | 完整发布包流水线，自动嵌入 PCK 与必要运行时；默认执行 VP8L + WOLFDLT1 Modes 1–3 统一无损媒体 stage，并自动发现最新 aggressive Windows 定制模板（官方模板仅回退，`--template` / `GODOT_TEMPLATE_WINDOWS` 可覆盖） |
| `package-android.sh` | Android APK (`.apk`) | Android 安装包构建、资源打包与对齐签名；`media.pak` 留在 APK 内直读，并自动发现最新 aggressive Android 定制模板（官方模板仅回退，`--template` / `GODOT_TEMPLATE_ANDROID` 可覆盖）；自动探测 Android SDK |
| `package/delta_media.py` | `WOLFDLT1` 统一无损媒体 staging 树 | 完整 VP8L、JPG 元数据剥离、Modes 1–3 有界深度差分自动择优，并递归验证全部图像 T=0；三端打包默认调用 |
| `package/lossless_media.py` | 单图像无损编码/择优库 | 提供 PNG/JPG 的 VP8L 与 JPG 纯元数据剥离候选，供 delta staging、测试与诊断复用 |
| `run_godot_headless.py` | Godot headless 运行包装 | 隔离编辑器设置，链接或复制模板与 keystore，检测 import/export 产物，超时或 teardown 挂起时回收进程树；三端打包与 smoke 自动调用 |
| `release_audit.py` | 发布包与仓库审计 | 拒绝 slim/test/debug/开发插件/engine-only IPA，扫描归档成员、发布文本、路径/联系方式泄露并校验 checksums；打包末尾自动执行，`--repo-scan` 检查仓库文本 |
| `build-godot-template.sh` | 定制 Godot 导出模板 | 拉取匹配源码并用 SCons 构建精简 Windows/Android 模板，产物在 `work/out/godot-template/out/<version>/` |
| `package/normalize_windows_integrity.sh` | 修复 Windows 可执行文件的 Low 完整性标签 | 在 Low 工作区生成的 NSIS Setup 会被 Windows 以低完整性启动，无法写 `%TEMP%`；脚本在不提权的前提下把文件改回 Medium，内容与哈希不变 |
| `package-playable.sh` | 快速便携测试包 | 供内部测试用的轻量级打包 |

## 5. 辅助子目录

- `tools/package/`：打包模版文件（NSIS 脚本模板 `ImoutoLife.nsi.in`、启动器脚本、图标及资源清单）。
- `tools/re/`：逆向工程分析辅助工具（Ghidra 脚本、字节码解析等）。
