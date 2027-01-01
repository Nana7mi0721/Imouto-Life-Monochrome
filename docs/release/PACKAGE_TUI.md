# 打包控制台（TUI / CLI）

> **当前版本口径（`0.2.0` 开发主干）**：最新已发布的 GitHub Release 仍为 `v0.1.5`；当前 `master` 为 `0.2.0` 开发主干。六端纯 Rust `wolf-shell` 打包流程（Windows / Android / iOS / HarmonyOS NEXT / Linux-CI / macOS-CI）已接入统一入口；真实候选冻结、实机验收与发布闸门均需单独确认，**未获用户当轮明示授权前不得发布 `v0.2.0`**。

`tools/package_tui.py` 是纯 Rust `wolf-shell` 六端（含 HarmonyOS NEXT）打包脚本的统一入口。控制台核心只用 Python 3.9+ 标准库（若已安装 `rich` 则自动启用彩色仪表盘，缺失时降级为纯文本）；真正的构建、媒体打包、NSIS 与签名仍由底层脚本与 Actions helper 完成。`windows` / `android` / `media-stage` 的统一无损媒体流程（VP8L + WOLFDLT1 v2）会调用 Pillow，因此这些 profile 要求当前 Python 解释器已安装 Pillow。

## 1. 模块架构

自模块拆分后，打包控制台采用**薄外观 + `tools/package/tui/` 10 模块**结构：

| 模块 | 职责 |
| --- | --- |
| `tools/package_tui.py` | 薄外观（thin facade）：保留向后兼容的导入、CLI 入口与既有测试的 `mock.patch.object` hook，全部实现委派至 `tools/package/tui/` |
| `tools/package/tui/__init__.py` | 包初始化与 host 注入接口（`set_host` / `host`） |
| `tools/package/tui/model.py` | 数据模型（`Profile`、`Options`、`Command`）、常量（`PROFILES`、`SIX_PLATFORMS`、`MACROS`、`ALL_PROFILE_CHOICES`）、配置读写与命令脱敏格式化 |
| `tools/package/tui/env.py` | 本机环境探测（Bash、Pillow、JDK/SDK/NDK、NSIS、Rust 目标、Android release 签名、Docker、OHOS CLT、GitHub 凭据、Actions workflows、delta/media.pak 缓存） |
| `tools/package/tui/matrix.py` | 六端就绪度与 `work/out/dist/` 产物矩阵（`PlatformStatus`、`inspect_six_matrix`、`detect_sha_mismatch`） |
| `tools/package/tui/planner.py` | 宏展开与子集校验（`expand_profile`）、命令计划（`build_commands`）、预检与玩家存档防覆盖扫描（`preflight`、`_scan_player_saves`） |
| `tools/package/tui/runner.py` | 命令执行、日志落盘、进程树终止、失败诊断、深度体检（`run_deep_diagnostics`）与 Windows Low Integrity 修复（`run_integrity_repair`） |
| `tools/package/tui/verify.py` | 产物规格与校验和检查、`build_manifest` 核对、`release_audit.py` 联动与六端矩阵审计（`run_six_matrix_audit`） |
| `tools/package/tui/ui.py` | 仪表盘、六端矩阵表格渲染（支持 `rich` 与纯文本）、交互选项编辑与 RayBurst 配置向导 |
| `tools/package/tui/menu.py` | 主菜单、单平台快速选择菜单与高级菜单循环 |
| `tools/package/tui/cli.py` | `argparse` 参数解析与 `main()` 入口 |

配套的底层 Python helper 位于 `tools/package/`：

- `ios_actions.py` / `ios_inject_data.py`：iOS Actions 触发下载与流式 Data 注入
- `linux_actions.py` / `linux_bundle.py` / `linux-packager/`：Linux x86_64 Actions 编译 + 本地极简 Docker 容器封装
- `macos_actions.py` / `macos_bundle.py`：macOS arm64 Actions 编译 + 本地离线 `.app.zip` 组装
- `artifact_verify.py`：跨端产物规格与校验（含 `verify_ohos_hap`、`desktop_specs` 等）
- `build_manifest.py` / `delta_media.py` / `render_nsis.py` / `env_probe.py`：候选清单、WOLFDLT1 v2 无损媒体、NSIS 模板渲染与环境探测

> **历史 Godot 流水线归档**：原 Godot 4.7.2 / `wolf-gdext` 相关 profile 与脚本（`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`ios-unsigned.yml` 等）已从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。

## 2. 启动与交互菜单

Windows 双击：

```text
tools\package_tui.bat
```

终端 / CI：

```bash
cd "$(git rev-parse --show-toplevel)"
py -3 tools/package_tui.py
py -3 tools/package_tui.py --matrix
py -3 tools/package_tui.py --list
```

`package_tui.bat` 探测解释器的顺序为：`PYTHON_BIN` → `py -3` → `python` → `python3`，优先选中 Python 3.9+ 且已安装 Pillow 的解释器，缺失 Pillow 时再回退到任意 Python 3.9+。

### 2.1 主菜单快捷键（`menu.py`）

| 按键 | 功能 | 说明 |
| --- | --- | --- |
| `1`（默认回车） | 六端构建/更新 | 执行 `release-six`（`windows` / `android` / `ios` / `ohos` / `linux-ci` / `macos-ci`），默认开启 `force=True`、`verify=True`、`reuse_latest=True` |
| `2` | 单平台构建 | 进入单平台快速菜单（`1` `windows`、`2` `android`、`3` `ios`、`4` `ohos`、`5` `linux-ci`、`6` `macos-ci`、`0` 返回） |
| `3` | 六端产物校验 | 运行 `run_six_matrix_audit`，清点体积、`SHA256SUMS.txt` 与提交一致性 |
| `4` | 修改版本号 | 更新并保存默认版本号到 `work/out/package_tui_config.json` |
| `5` | 高级菜单 | 进入全部 profile、旧宏、原生 macOS/Linux、媒体缓存、RayBurst 与体检菜单 |
| `0` / `q` | 退出 | 正常退出 |

### 2.2 高级菜单快捷键（`menu.py`）

| 按键 | 目标 | 说明 |
| --- | --- | --- |
| `1` | `windows` | Windows 纯 Rust 单文件版（ZIP + 可选 NSIS） |
| `2` | `android` | Android arm64 纯 Rust 正式签名 release APK |
| `3` | `ios` | iOS 纯 Rust Metal 壳：Actions + 本地注入 full IPA |
| `4` | `ios-inject` | 手动向 iOS shell engine-only IPA 注入 Data |
| `5` | `cli` | 诊断 CLI 包（不含游戏数据） |
| `6` | `macos` | Apple Silicon `.app` + DMG（原生 macOS） |
| `7` | `linux` | Linux / SteamOS AppImage + `tar.gz`（原生 Linux） |
| `8` | `release-all` | 旧五端组合（Windows 上复用已核验 `macos` + `linux`，执行三端并严格校验） |
| `9` | `release-four` | 四端组合（Windows + Android + iOS + 原生 Linux） |
| `h` | `ohos` | HarmonyOS NEXT arm64 未签名 HAP（`--profile release-dist`） |
| `l` | `linux-ci` | Linux x86_64 Actions → 本地极简 Docker 封装（AppImage + `tar.gz`） |
| `x` | `macos-ci` | macOS arm64 Actions → 本地离线 unsigned `.app.zip` |
| `s` | `release-six` | Windows 一机六端（支持 `--platforms` 子集与 `--reuse-latest`） |
| `t` | `release` | 旧三端宏（`windows` + `android` + `ios`） |
| `a` | `all` | `cli` + `windows` + `android` + `ios` |
| `m` | `media-stage` | 预生成 / 核验 WOLFDLT1 v2 无损媒体 staging |
| `d` | `diagnose` | 环境体检与仓库隐私路径审计（`release_audit.py --repo-scan`） |
| `n` | `integrity` | 检测并修复 Windows Low Integrity 可执行文件 |
| `r` | `rayburst` | 配置/检测本地 RayBurst 下载加速 |
| `c` | `config` | 修改并保存默认版本 / 数据根 / `skip-build` |
| `p` | `list` | 查看全部 profile 详情 |
| `0` | 返回主菜单 | 回到主菜单 |

## 3. Profile 与宏（`model.py`）

`SIX_PLATFORMS = ("windows", "android", "ios", "ohos", "linux-ci", "macos-ci")`。

| profile / 宏 | 底层脚本 / 入口 | 产物与说明 |
| --- | --- | --- |
| `windows` | `tools/package-shell.sh` | `work/out/dist/shell/<version>/`（`Imouto Life.exe`、流式 ZIP、可选 NSIS 安装器、`SHA256SUMS.txt`） |
| `android` | `tools/package-shell-android.sh` | `work/out/dist/shell-android/<version>/ImoutoLife-<version>-shell-android-arm64.apk` + `SHA256SUMS.txt`（纯 release 正式签名，拒绝 `--debug`） |
| `ohos` | `tools/build-shell-ohos.sh` | `work/out/dist/shell-ohos/<version>/ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap` + `SHA256SUMS.txt`（`--profile release-dist` 未签名 HAP） |
| `ios` | `tools/package/ios_actions.py` + `tools/package/ios_inject_data.py` | 触发/拉取 `ios-shell-unsigned.yml` 的 engine-only IPA 并本地流式注入 Data，输出 `work/out/dist/shell-ios/<version>/ImoutoLife-<version>-shell-ios-arm64-full.ipa` + `SHA256SUMS.txt` |
| `linux-ci` | `tools/package/linux_actions.py` | 触发/复用 `.github/workflows/linux-shell-build.yml` 编译二进制（不上传 Data），在本地极简 Docker 容器 `imouto-linux-packager` 中封装 `AppImage` + `tar.gz` 到 `work/out/dist/linux-shell/<sha>/<version>/` |
| `macos-ci` | `tools/package/macos_actions.py` | 触发/复用 `.github/workflows/macos-shell-build.yml` 编译 arm64 二进制（不上传 Data），本地离线组装 `ImoutoLife.app`、审计并打包 `ImoutoLife-<version>-shell-macos-arm64-unsigned.app.zip` 到 `work/out/dist/macos-shell/<sha>/<version>/` |
| `macos` | `tools/package-shell-macos.sh` | 原生 Apple Silicon macOS 上生成 `.app`、DMG 与签名回执（默认 `unsigned`） |
| `linux` | `tools/package-shell-linux.sh` | 原生 x86_64 glibc Linux 上使用本地 `appimagetool` 与 `runtime` 生成 `AppImage` 与 `tar.gz` |
| `ios-inject` | `tools/package/ios_inject_data.py` | 手动把已暂存的 `Data/`（含 `media.pak` 与干净 `System.sav`）注入现有 engine-only IPA |
| `media-stage` | `tools/package/delta_media.py` | 预生成/核验 `work/out/delta/shell-<version>/media-src`（`schema=wolf-lossless-media-v2`） |
| `cli` | `tools/package.sh` | 诊断 CLI 包（不含游戏数据） |
| `release-six` | 宏 | `("windows", "android", "ios", "ohos", "linux-ci", "macos-ci")`（支持 `--platforms` 逗号分隔子集） |
| `harmony` | 宏 | `("ohos",)` |
| `release` | 宏 | `("windows", "android", "ios")` |
| `all` | 宏 | `("cli", "windows", "android", "ios")` |
| `release-four` | 宏 | `("windows", "android", "ios", "linux")` |
| `release-all` | 宏 | `("windows", "android", "ios", "macos", "linux")` |
| `verify` | 特殊入口 | 不构建，校验已有产物（含结构、校验和与 `release_audit.py`） |

### 3.1 跨端无损媒体缓存复用

组合宏运行期间，TUI 优先复用本地已校验的 `WOLFDLT1` v2 staging（`work/out/delta/shell-<version>/media-src`，要求 `delta-report.json` 中 `schema=wolf-lossless-media-v2`）以及同版本产出的 `media.pak` 缓存（例如 `windows` 生成后自动传给 `android` / `ohos` 的 `--media-pak` 与 `ios` 注入阶段）。传入 `--force` 时强制重建，不复用已有 `media.pak`。

### 3.2 Linux-CI 与 macOS-CI Actions 链路

- **`linux-ci`**：调用 `tools/package/linux_actions.py`，触发或复用 `.github/workflows/linux-shell-build.yml`（`ubuntu-22.04`、`release-dist`、GTK-free `xdg-portal`，不上传游戏 Data）；下载校验 `wolf-shell` + `build.json` 后，在本地 `tools/package/linux-packager/` 极简 Docker 镜像 `imouto-linux-packager` 中以只读挂载封装 `AppImage` + `tar.gz` 并写入 `package.json` 与 `SHA256SUMS.txt`。支持 `--reuse-latest`、`--skip-docker`、`--no-rayburst`。
- **`macos-ci`**：调用 `tools/package/macos_actions.py`，触发或复用 `.github/workflows/macos-shell-build.yml`（`macos-15`、`aarch64-apple-darwin`、`MACOSX_DEPLOYMENT_TARGET=11.0`，不上传游戏 Data）；下载校验 thin arm64 Mach-O 与 `build.json` 后，本地离线调用 `macos_bundle.assemble` 组装 `ImoutoLife.app`、执行 `macos_bundle.verify_bundle` 与 `release_audit.py --platform macos-shell`，最终打包 unsigned `.app.zip` 并写入 `build-info.json` 与 `SHA256SUMS.txt`。支持 `--reuse-latest`、`--skip-pack`、`--macos-build-number`、`--no-rayburst`。
- **`ios`**：调用 `tools/package/ios_actions.py` 触发/复用 `.github/workflows/ios-shell-unsigned.yml`（`macos-15`），下载内部 engine-only IPA 后经 `tools/package/ios_inject_data.py` 流式注入 Data 与可选 CJK 字体，输出可重签 full IPA。**engine-only IPA 禁止上传 GitHub Release 或任何面向用户的发布资产**。

### 3.3 RayBurst 下载加速

`ios_actions.py`、`linux_actions.py` 与 `macos_actions.py` 下载 GitHub Actions artifact 时优先使用本机回环 RayBurst（Aria2 JSON-RPC `127.0.0.1:29100` → Extension API `127.0.0.1:29110`），不可用或失败时自动回退内置 HTTP。传 `--no-rayburst` 可强制使用内置 HTTP。

## 4. CLI 参数（`cli.py`）

| 参数 | 说明 |
| --- | --- |
| `--list` | 输出环境探测与全部 profile 后退出 |
| `--matrix` | 输出六端就绪度与产物矩阵后退出（可配合 `--verify` 复算 SHA-256） |
| `--profile <name>` | 执行指定 profile 或宏（不填则进入交互菜单） |
| `--version V` | 覆盖版本号（默认取配置文件或根 `Cargo.toml` `[workspace.package].version`） |
| `--data-root DIR` | 解包 Data 根目录（默认 `work/Data`） |
| `--platforms CSV` | **仅对 `release-six` 生效**：逗号分隔的目标子集，可选 `windows,android,ios,ohos,linux-ci,macos-ci` |
| `--reuse-latest` | `linux-ci` / `macos-ci` 优先复用同提交成功的 Actions run |
| `--skip-docker` | `linux-ci` 仅下载并校验二进制，跳过 Docker 封装 |
| `--skip-pack` | `macos-ci` 仅下载并校验 Mach-O，跳过 `.app.zip` 封装 |
| `--skip-build` | 复用已有编译产物 |
| `--force` | 替换已有输出目录/文件 |
| `--dry-run` | 只打印命令并做预检 |
| `--yes` | 跳过执行前确认 |
| `--verify` | 构建后校验产物（配合 `--matrix` 时逐文件重算 SHA-256） |
| `--verify-only` | 仅严格校验所选平台及来源，不构建或派发（须搭配 `--profile`，不能与 `--dry-run` 同用） |
| `--macos-build-number N` | `CFBundleVersion`（默认沿用原生脚本推导规则） |
| `--macos-sign MODE` | `unsigned` / `ad-hoc` / `developer-id`（默认 `unsigned`） |
| `--macos-notarize` | 要求公证（需 `--macos-sign developer-id`） |
| `--linux-appimagetool` / `--appimagetool` | 原生 `linux` 本地 `appimagetool` 路径（默认 `APPIMAGETOOL`） |
| `--linux-runtime-file` / `--runtime-file` | 原生 `linux` 可信 runtime 路径（默认 `APPIMAGETOOL_RUNTIME_FILE`） |
| `--linux-binary` / `--linux-bin` | 原生 `linux` 复用可信 `wolf-shell`（需同目录 `build.json`） |
| `--ios-ipa PATH` | `ios-inject` 输入 IPA（须同时保留同名 `.ipa.json`） |
| `--ios-out PATH` | iOS 输出路径（文件名须为 `ImoutoLife-<version>-shell-ios-arm64-full.ipa`） |
| `--ios-font PATH` | iOS 可选 CJK 字体（默认探测 `work/out/ios-fonts/NotoSansCJKsc-Bold.otf`） |
| `--ios-ref REF` | `ios` profile 触发 Actions 的分支/标签（默认当前分支） |
| `--ios-run-id ID` | 复用本地记录中已核验的 iOS Actions run id，不触发新构建 |
| `--no-rayburst` | Actions artifact 下载禁用 RayBurst，强制使用内置 HTTP |
| `--no-pause` | 供 `package_tui.bat` 使用：结束后不暂停 |

## 5. 常用命令

```bash
# 查看六端就绪度与产物矩阵（加 --verify 复算 SHA-256）
py -3 tools/package_tui.py --matrix
py -3 tools/package_tui.py --matrix --verify

# 查看环境与全部 profile
py -3 tools/package_tui.py --list

# 六端预览 / 子集预览
py -3 tools/package_tui.py --profile release-six --reuse-latest --dry-run
py -3 tools/package_tui.py --profile release-six --platforms linux-ci,macos-ci --dry-run
py -3 tools/package_tui.py --profile ohos --dry-run

# 单独执行 linux-ci / macos-ci（优先复用同提交成功 run）
py -3 tools/package_tui.py --profile linux-ci --reuse-latest
py -3 tools/package_tui.py --profile linux-ci --reuse-latest --skip-docker
py -3 tools/package_tui.py --profile macos-ci --reuse-latest
py -3 tools/package_tui.py --profile macos-ci --reuse-latest --skip-pack

# 传统单端预览与校验
py -3 tools/package_tui.py --profile release --dry-run
py -3 tools/package_tui.py --profile windows --skip-build --yes --verify
py -3 tools/package_tui.py --profile android --verify --yes
py -3 tools/package_tui.py --profile ios --ios-run-id 123456789 --yes
py -3 tools/package_tui.py --profile verify

# 单独审计 HarmonyOS NEXT HAP
python tools/release_audit.py --platform ohos-shell --ohos-hap work/out/dist/shell-ohos/0.2.0/ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap
```

非交互环境执行实际打包必须带 `--yes`。`--dry-run` 不需要确认。

## 6. 日志、校验与审计

每次实际执行都会写入 `work/out/package-logs/<YYYYmmdd-HHMMSS>-<profile>.log`（`work/` 已被 git 忽略）。

校验与审计流程：

- Windows：PE AMD64 头检查、NSIS Low Mandatory Level 检查、`SHA256SUMS.txt`、玩家存档防覆盖扫描与 `release_audit.py`。
- Android：ZIP 容器检查、ELF64 AArch64、`apksigner` 正式签名 SHA-256 与 `release_audit.py`。
- iOS：full IPA 命名与容器检查、禁止上传 engine-only IPA 与 `release_audit.py`。
- HarmonyOS NEXT：`artifact_verify.verify_ohos_hap` 与 `release_audit.py --platform ohos-shell --ohos-hap <path>`，检查 `libs/arm64-v8a/libwolf_shell.so`（ELF64 AArch64）、`module.json`（含 `orientation=auto_rotation_landscape`）及 `resources/rawfile/wolf_data/` manifest/stamp 与禁带玩家存档规则。
- Linux / macOS：架构、来源提交、回执（`package.json` / `build-info.json`）、`SHA256SUMS.txt` 与 `release_audit.py`。
- 仓库隐私审计：`python tools/release_audit.py --repo-scan`。

校验通过末尾输出 `RELEASE_AUDIT_OK`；出现 `RELEASE_AUDIT_FAIL` 时不得发布。

## 7. 限制

- `ohos` 产物当前为**未签名测试 HAP**（`--build-unsigned-hap --profile release-dist`），正式分发仍需签名与真机验收。
- `macos-ci` 产物为**未签名 `.app.zip` 测试候选**，不等同于已签名/公证 `.dmg`。
- `linux-ci` 封装依赖本机 Docker Desktop 可用；`--skip-docker` 可先仅下载并校验二进制。
- `ios-actions` 下载的 engine-only IPA 仅供本地注入 Data，**禁止**上传到 GitHub Release 或任何面向用户的发布资产。
- 本工具不创建 tag/Release，也不上传任何发布资产。
