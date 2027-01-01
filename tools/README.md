# 工具与自动化脚本索引（tools/）

本目录包含纯 Rust `wolf-shell` 工程构建、基准验证、三端打包发布及逆向审计所需的脚本与辅助工具。

> **历史 Godot 脚本归档**：原 Godot 4.7.2 / `wolf-gdext` 脚本（`build-godot*.sh`、`build-android.sh`、`build-ios.sh`、`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`smoke-godot.sh`、`parity-godot.sh`、`audit-godot.sh`、`run_godot_headless.py`、`export_preset_template.py` 等）已于 Wave 1（`b8a6592`）从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。

## 1. 环境配置

| 脚本 | 说明 | 示例 |
|---|---|---|
| `env.sh` | Bash 环境变量初始化（自动定位项目根、添加 cargo/cmake/ffmpeg 路径） | `source tools/env.sh` |
| `env.ps1` | PowerShell 环境变量初始化 | `. tools/env.ps1` |
| `setpath.ps1` | 永久添加工具链路径至 Windows 用户 PATH | `powershell -File tools/setpath.ps1` |

## 2. 构建与基准脚本

| 脚本 | 目标平台 | 说明 |
|---|---|---|
| `build-shell-android.sh` | Android (`aarch64-linux-android`) | 交叉编译或 clippy 检查 `wolf-shell` cdylib（API 26，`libwolf_shell.so`） |
| `build-shell-ios.sh` | iOS (`aarch64-apple-ios`) | 在 macOS 上编译或 clippy 检查 `wolf-shell` staticlib（`libwolf_shell.a`） |
| `bench-shell.py` | 桌面宿主 | 运行 `wolf-shell` 启动/帧时间/图集/内存基准并输出诊断报告 |
| `media-raw`（`wolf-game` bin） | 任意宿主 | 用运行时同款 `image` 解码器批量输出 `WOLFRAW1` RGBA，供媒体打包器消除跨语言 JPEG IDCT 差异 |
| `media-pack`（`wolf-format` bin） | 任意宿主 | 将无损媒体 staging 树与 manifest 封包为 `Data/media.pak` |

## 3. 打包与发布

| 脚本 | 产出物 | 说明 |
|---|---|---|
| `package_tui.py` / `package_tui.bat` | 统一打包控制台 | 交互菜单与 `--profile` CLI，覆盖 `windows`、`android`、`ios`、`ios-inject`、`media-stage`、`cli` 与 `release`（`windows`+`android`+`ios`）/`all` 宏；跨端复用本地无损 `media.pak` 缓存并自动调用 `release_audit.py`；见 `docs/release/PACKAGE_TUI.md` |
| `package-shell.sh` | Windows 单文件便携版 ZIP（可选 NSIS） | 流式生成 `ImoutoLife-<version>-shell-windows-amd64.zip`（`media.pak` 为 `ZIP_STORED`）、校验 PE AMD64、可选 `--nsis` 生成安装器 |
| `package-shell-android.sh` | Android 正式签名 release APK | **仅支持 `:app:assembleRelease`**（`--debug` 直接报错退出）；强制要求正式签名（`--keystore`/`IMOUTO_KEYSTORE_FILE`、`--ks-user`/`IMOUTO_KEY_ALIAS`、`IMOUTO_KEYSTORE_PASSWORD`/`--ks-pass-file`），校验 `apksigner` SHA-256 指纹与 ELF64 AArch64 |
| `package-shell-ios.sh` | iOS engine-only 未签名 IPA | macOS / Actions 专用脚本：通过 XcodeGen + `xcodebuild` 生成不含 `Data/` 的引擎壳 IPA（**仅内部 artifact，禁止上传 Release**） |
| `inject-ios-data.sh` | iOS 完整 Data 注入封装 | `package/ios_inject_data.py` 的 Bash 封装，按 `release-data.manifest` 重新 staging 干净 Data 后注入 IPA |
| `package/ios_inject_data.py` | iOS 流式 Data 注入器 | 使用 Python `zipfile` 流式注入 Data 与可选字体，`media.pak` 及已压缩媒体使用 `ZIP_STORED`，拒绝本地 `SaveData*.sav` |
| `package/ios_actions.py` | iOS Actions 引擎壳下载器 | 仅用 Python 标准库触发/轮询 `.github/workflows/ios-shell-unsigned.yml`，校验并下载 engine-only IPA；经 `rayburst_downloader.py` 优先使用本机 RayBurst 并自动回退 HTTP |
| `package/rayburst_downloader.py` | RayBurst/Aria2 本地下载器 | 管理本机 RayBurst 配置解析、受限权限保存、端口探测与产物下载 |
| `package/env_probe.py` | 只读环境探测模块 | 探测 Android SDK/NDK、Rust 目标、媒体 staging、Git/GitHub 与 Android 发布签名配置，供 `package_tui.py` 调用 |
| `package/artifact_verify.py` | 产物验真与审计模块 | 发布产物清单、PE/ZIP 魔数、Low IL 检查、SHA-256 校验及 `release_audit.py` 调度 |
| `package/delta_media.py` | `WOLFDLT1` 统一无损媒体 staging 树 | 完整 VP8L、JPG 元数据剥离、Modes 1–3 有界深度差分自动择优，并递归验证全部图像 T=0 |
| `package/lossless_media.py` | 单图像无损编码/择优库 | 提供 PNG/JPG 的 VP8L 与 JPG 纯元数据剥离候选 |
| `package/release_data.py` | 发行 Data 清单校验与 staging | 依据 `release-data.manifest` 安全复制与校验明文 Data 文件 |
| `package/android_data.py` | Android 资产校验辅助 | Android Data manifest / APK 载荷校验辅助 |
| `package/render_nsis.py` | NSIS 脚本渲染 | 渲染 `tools/package-shell.sh` 内 `write_shell_nsis_template()` 生成的 NSIS 模板（注入版本/图标/路径配置） |
| `package/normalize_windows_integrity.sh` | 修复 Windows Low 完整性标签 | 在不提权前提下把 Low-IL 的 Setup 可执行文件改回 Medium，内容与哈希不变 |
| `package/windows_version_language.py` | PE 版本资源语言修正 | 将 `RT_VERSION` 语言调整为简体中文（`0x0804`）并重算 PE checksum |
| `package/make_windows_icon.py` | Windows 多帧 ICO 构建 | 从 `icon_windows.png` 生成九帧 ICO |
| `release_audit.py` | 发布包与仓库审计 | 拦截 `*.wolf`、`*.keystore`、`*.jks`、`*.p12`、`*.mobileprovision`、`SaveData*.sav`/`*.sav.*`/`_bg_resume.sav`、slim/debug/engine-only IPA；校验 PE AMD64 / ELF64 AArch64 / Mach-O arm64 与 `ImoutoLife-*-shell-ios-arm64-unsigned-full*.ipa`；支持 `--repo-scan` |
| `package.sh` / `package.ps1` | 诊断 CLI 包 | 构建 `wolf-cli` 与 `Play-ImoutoLife.cmd`（不含游戏数据） |
| `package-playable.sh` | legacy 便携测试包 | 历史 `wolf-launcher` + `wolf-cli` 快速测试包 |

## 4. 审计、测试与逆向辅助

- 打包与脚本单元测试：`tools/test_*.py` 与 `tools/package/test_*.py`（运行 `python -m unittest discover -s tools -p "test_*.py"` 与 `python -m unittest discover -s tools/package -p "test_*.py"`）。
- 字节码与评审工具：`audit_bytecode.py`、`pack_review_bundle.py`、`pack_gemini_review.py`、`pack_offline_deps.py`、`split_review_bundle.py`。
- `tools/package/`：打包模板与辅助文件（启动器模板、图标及 `release-data.manifest`、`text_cleanup_map.toml`）。
- `tools/re/`：逆向工程分析辅助工具（Ghidra 脚本、字节码解析等）。
