# 打包控制台（TUI / CLI）

`tools/package_tui.py` 是现有打包脚本的统一入口，仿照姊妹作的
`release_tui.py`。控制台核心只用 Python 3.9+ 标准库（若已安装
`rich` 则自动启用彩色状态仪表盘，缺失时优雅降级为纯文本）；真正的导出、
媒体打包、NSIS 与签名仍由 `tools/package*.sh` 完成。Godot/Android/
`media-stage` 的统一无损媒体流程（VP8L + WOLFDLT1 v2）会调用 Pillow，
因此这些 profile 要求当前 Python 解释器已安装 Pillow。
iOS 的 engine-only IPA 由 GitHub Actions 在 `macos-latest` 上使用
aggressive iOS 定制模板构建，TUI 只负责触发/下载并在本机注入 Data；
本机不需要安装 macOS、Xcode 或 iOS 工具链。

本机基准工具链（2026-12-11）：Python 3.14.7（`py -3`）/ 3.10.11
（`python`）、Pillow 12.2.0+、Rust、NSIS 3.13、Godot 4.7.2。
`package_tui.bat` 仿照姊妹作 `release_packager.bat` 的探测链路：
优先校验用户显式指定的 `PYTHON_BIN`（支持带引号及 `.bat`/`.cmd` 封装器），
随后按 `py -3` → `python` → `python3` 顺序**实际执行**版本与 `PIL`
校验（绕过 Microsoft Store stub），优先选中 Python 3.9+ 且已安装
Pillow 的解释器，缺失 Pillow 时再回退到任意 Python 3.9+；TUI 会把
同一个解释器通过 `PYTHON_BIN` / `PYTHON` 传给底层脚本。

## 1. 启动

Windows 双击：

```text
tools\package_tui.bat
```

终端 / CI：

```bash
cd "$(git rev-parse --show-toplevel)"
py -3 tools/package_tui.py
py -3 tools/package_tui.py --list
```

无参数进入交互菜单；菜单会显示 Git 分支/状态、Python/Pillow、Bash、
Godot、NSIS、导出模板状态（Windows/Android 显示定制/官方/缺失，iOS 走
Actions 构建）、Android SDK/JDK/NDK 与 `aarch64-linux-android` Rust 目标、
Android debug/release keystore 状态、定制 aggressive 模板、GitHub Actions
就绪度（repo / 凭据候选 / workflow）、
RayBurst 下载器状态、iOS 字体、数据根、`WOLFDLT1` 媒体 v2
staging 与 `media.pak` 新旧状态、以及本地候选 iOS engine-only IPA。
显式指定解释器时可设 `PYTHON_BIN=<python.exe>`。
`package_tui.bat` 在携带 CLI 参数或非 0 退出时暂停以便查看结果，
交互菜单按 `q` 正常退出时直接关闭窗口；加 `--no-pause` 可始终关闭暂停。

## 2. Profile

| profile | 产物 | 前置条件 |
| --- | --- | --- |
| `cli` | `work/out/dist/<version>/` 诊断 CLI 包 | Rust 工具链 |
| `playable` | `work/out/dist/<version>-playable/` 可双击完整包 | `work/Data`、Rust |
| `godot` | `work/out/dist/godot/<version>/` + zip/setup（standard-lossless） | Godot 4.7.x、NSIS 3.13、Pillow、`work/Data`、aggressive Windows 模板（默认自动发现） |
| `android` | `work/out/dist/android-debug/<version>/*.apk`（standard-lossless，debug 签名） | aggressive Android 模板（默认自动发现）、JDK、Android SDK、NDK、Pillow、`work/Data` |
| `ios` | `work/out/dist/ios/<version>/ImoutoLife-<version>-ios-arm64-unsigned.ipa` + `SHA256SUMS.txt` | GitHub 仓库 + Actions 写权限凭据 + 网络；`work/Data`（或已打包 Data）；可选 iOS 字体；**不需要 macOS/Xcode** |
| `ios-inject` | 指定输出 IPA（手动兜底） | engine-only IPA（自动探测本地候选）、含 `media.pak` 的 Data |
| `media-stage` | `work/out/delta/<version>/media-src` + `delta-report.json` | `media-raw`、Pillow、`work/Data` |
| `windows-all` | 依次执行 playable、godot | 同各 profile |
| `all` | 依次执行 cli、playable、godot、android、ios（`godot` 产出 v2 staging 与 packaged Data 后自动给 `android`/`ios` 复用） | 同各 profile |
| `verify` | 不构建，校验已有产物（含 `release_audit.py`） | Python 标准库 |

`ios` profile 的完整链路：

1. 调用 `tools/package/ios_actions.py` 触发 `.github/workflows/ios-unsigned.yml`
   （`workflow_dispatch`，inputs 为 `version` 与 `request_id`）；workflow 在
   `macos-latest` 上以 aggressive iOS 定制模板构建并上传 engine-only IPA 与
   iOS 导出模板 artifact。
2. 轮询该 run 直到 `success`（失败时列出失败步骤），按 GitHub artifact digest、
   `SHA256SUMS.txt`、ZIP CRC 与模板必需文件校验后下载到：
   - `work/out/ios-actions/ImoutoLife-<version>-ios-arm64-unsigned-engine.ipa`
   - `work/out/godot-template/out/4.7.2-aggressive/ios/ios.zip`
   下载时若本机 RayBurst 可用则优先经 RayBurst（RPC 29100 / Extension API
   29110），不可用或失败时自动回退内置 HTTP（详见 §2.1）。
3. 调用 `tools/inject-ios-data.sh`，先按 `release-data.manifest` 从
   `work/out/dist/godot/<version>/Data`（缺失时回退 `--data-root` 中含
   `media.pak` 的 Data）重新 staging 一份干净 Data：只复制发行清单文件、
   `media.pak` 与干净的 `Save/System.sav`，忽略本地编号存档；再与自动探测到的
   `work/out/ios-fonts/NotoSansCJKsc-Bold.otf` 注入 engine-only IPA，写出
   `work/out/dist/ios/<version>/ImoutoLife-<version>-ios-arm64-unsigned.ipa`
   并更新同目录 `SHA256SUMS.txt`。

定制模板可反复复用：Windows/Android 默认自动发现并复用
`work/out/godot-template/out/*-aggressive/{windows,android}/` 下最新且非空的模板，
每次打包只临时写入 `godot/export_presets.cfg` 并在退出时恢复，不会重新编译；
官方 `export_templates` 只在找不到定制模板时作为回退。iOS 在 Actions 上按
`Godot 版本 + tools/build-godot-template.sh/tools/env.sh 哈希` 恢复模板缓存，
命中时跳过模板编译；本地 `ios.zip` + `ios.zip.sha256` + `ios.template.json`
校验通过且模板哈希与本次 run 一致时，`ios_actions.py` 还会跳过模板 artifact 的
重复下载（只下载约 25 MB 的 engine-only IPA）。只有 Godot 版本变化、模板脚本变化、
本地模板损坏或 Actions 缓存/artifact 过期时才会重新制作模板。

凭据按 `GH_TOKEN` → `GITHUB_TOKEN` → `work/out/github_token.txt` →
`gh auth token` → `git credential fill` 顺序自动尝试；helper 只用 Python
标准库，不依赖本机 `gh`、`jq` 或 `unzip`。`--ios-ref` 指定触发 workflow 的
分支/标签（默认当前分支），`--ios-run-id N` 复用已有 run 只下载不触发。
实跑需要 token 具备 Actions 写权限（dispatch）与读取权限；`--dry-run` 会把
`--dry-run` 传给 helper，仅打印计划，不访问网络、不写产物。

### 2.1 RayBurst 加速下载

`ios_actions.py` 下载 GitHub Actions artifact 时优先使用本机 RayBurst（只允许
回环地址 `127.0.0.1` / `localhost` / `::1`）：

1. 若探测到 Aria2 JSON-RPC（默认 `127.0.0.1:29100`）可用，优先通过 RPC 下载；
2. 否则走 RayBurst Extension API（默认 `127.0.0.1:29110`）的 `/add` + `/tasks`；
3. 任何配置缺失、不可达、桌面端取消、超时或下载失败都会打印告警并自动回退
   内置 HTTP 下载，不阻断打包。

配置优先级从低到高：RayBurst 桌面端 `config.json`（自动读取端口/密钥/目录，
密钥永不打印）→ 仓库未跟踪的 `work/out/rayburst.json` → 环境变量
（`LWSMF_RAYBURST_*` 或 `RAYBURST_SECRET` / `RAYBURST_RPC_SECRET` /
`RAYBURST_PORT` / `RAYBURST_RPC_PORT` / `RAYBURST_DOWNLOAD_DIR`）→ helper 参数
`--rayburst-port` / `--rayburst-rpc-port` / `--rayburst-dir`。

交互菜单 `[r]` 可配置并检测 RayBurst，配置写入 `work/out/rayburst.json`
（Windows 用 `icacls` 限制为当前用户，非 Windows 为 `0600`）。`--no-rayburst`
或 `LWSMF_NO_RAYBURST=1` 可强制使用内置 HTTP；仪表盘会显示
`OK / WARN / OFF / HTTP` 状态。`--dry-run` 只打印 RayBurst 配置来源，不探测、
不联网。

### 2.2 版本号与导出预设

TUI 的 `--version` 可以直接用于新版本打包：Windows 的
`application/file_version` / `product_version`、Android 的 `version/name` /
`version/code`、iOS 的 `application/short_version` / `application/version` 会在
导出前由 `tools/package/export_preset_template.py` 临时写入对应 preset
（`version/code` 与 iOS build 统一按 `major*10000 + minor*100 + patch` 计算，
如 `0.1.5` → `105`），脚本退出（含失败）时通过 trap 恢复
`godot/export_presets.cfg`，不需要为每次打包手工提交预设版本号。

Android profile 沿用 `tools/package-android.sh` 的默认 debug 签名，适合本地
安装。为避免覆盖正式 release APK，TUI 会把 debug 产物隔离到
`android-debug`，并显式传 `--debug --out-dir`；
`work/out/dist/android/<version>` 只保留底层脚本的正式 release 输出。
正式 release 签名请直接使用底层脚本的
`--release --keystore ...`。本工具不保存、不打印任何口令；环境仪表盘只显示
`work/out/android/private/*.keystore|*.jks` 或
`GODOT_ANDROID_KEYSTORE_RELEASE_PATH` 指向文件的存在性。

Android 预检会在 `JAVA_HOME` / `JAVA21_HOME`、常见 Windows JDK 安装根、
`ANDROID_NDK_HOME` / `ANDROID_SDK_ROOT`、Android SDK 的 `ndk/` 目录与
已挂载盘符的 `ProgramData/android-sdk` 中探测 JDK 与 NDK；Android SDK 按
`ANDROID_HOME` / `ANDROID_SDK_ROOT`、`ProgramData/android-sdk`、
`LOCALAPPDATA/Android/Sdk` 探测并校验 `platform-tools` 与 `build-tools`，
底层脚本会自动导出 `ANDROID_HOME` / `ANDROID_SDK_ROOT`。显式环境变量仍优先。
NDK 预检读取 `source.properties` 的 `Pkg.Revision`，不依赖目录名。

Windows/Android 标准 profile 会优先复用
`work/out/delta/<version>/media-src`，并把已构建的
`work/out/godot-template/out/*-aggressive/` 模板通过 `--template` 传给
底层脚本；直接调用底层脚本且未传 `--template` 时也会默认自动发现最新
aggressive 定制模板，官方模板仅回退。显式 `--template` 或
`GODOT_TEMPLATE_WINDOWS` / `GODOT_TEMPLATE_ANDROID` / `GODOT_TEMPLATE_IOS`
始终优先。若 delta 源不存在，底层脚本仍可按其默认路径生成，CLI 会显示实际命令。
Windows NSIS 自动选择
`work/out/tools/nsis-*/nsis-*/makensis.exe` 中版本最高者；也可用
`MAKENSIS_BIN` 或 `--makensis PATH` 显式覆盖。

## 3. 常用命令

```bash
# 只列出 profile
py -3 tools/package_tui.py --list

# 只打印命令并做预检（不会构建或复制大文件）
py -3 tools/package_tui.py --profile cli --dry-run
py -3 tools/package_tui.py --profile godot --dry-run
py -3 tools/package_tui.py --profile ios --dry-run
py -3 tools/package_tui.py --profile all --dry-run

# 构建单个渠道并在结束后校验
py -3 tools/package_tui.py --profile playable --yes --verify

# Windows 两连：playable + Godot
py -3 tools/package_tui.py --profile windows-all --yes --verify

# 复用已有 release 产物
py -3 tools/package_tui.py --profile godot --skip-build --yes

# 覆盖已有输出目录
py -3 tools/package_tui.py --profile godot --force --yes

# iOS：触发 GitHub Actions，等待完成并下载，再在本地注入 Data
py -3 tools/package_tui.py --profile ios --yes

# 复用已完成的 Actions run（不重新触发构建）
py -3 tools/package_tui.py --profile ios --ios-run-id 123456789 --yes

# 手动兜底：向已有的 engine-only IPA 注入私有 Data
# 默认自动选择 work/out/dist/godot/<version>/Data；
# 也可显式传 --data-root 指定已含 media.pak 的 Data；
# 默认自动探测 work/out/ios-fonts/NotoSansCJKsc-Bold.otf。
py -3 tools/package_tui.py --profile ios-inject \
  --ios-ipa work/out/ios-actions/ImoutoLife-0.1.4-ios-arm64-unsigned-engine.ipa \
  --ios-out work/out/dist/ios/0.1.4/ImoutoLife-0.1.4-ios-arm64-unsigned.ipa \
  --ios-font work/out/ios-fonts/NotoSansCJKsc-Bold.otf \
  --yes

# 只校验现有产物
py -3 tools/package_tui.py --profile verify
```

非交互环境执行实际打包必须带 `--yes`，避免 CI 里误触长时间构建。
`--dry-run` 不需要确认。

## 4. 日志与校验

每次实际执行（以及支持原生 `--dry-run` 的脚本预检）都会写入：

```text
work/out/package-logs/<YYYYmmdd-HHMMSS>-<profile>.log
```

日志同时回显到终端，失败时保留完整输出。`work/` 已被 git 忽略。

`ios` profile 注入成功后会把完整 IPA 的 SHA-256 写入
`work/out/dist/ios/<version>/SHA256SUMS.txt`（engine-only IPA 只保留在
`work/out/ios-actions/`，禁止作为 Release 资产上传）。

`--verify` / `profile verify` 检查：

- 预期文件是否存在、是否为空；
- Android 会优先检查已存在的 `android-debug`
  产物，同时保留对正式 `android` release 目录的检查；
  两者都存在时都校验；
- Windows `.exe` / `.dll` 是否有 `MZ` 头；Windows Setup 额外检查是否误带 Low Mandatory Level；
- `.zip` / `.apk` / `.ipa` 是否是 ZIP 容器；
- `checksums.txt` / `SHA256SUMS.txt` 能否解析、路径是否逃逸、SHA-256 是否一致；
- 对已存在的 Godot/Android/iOS 发布产物联动执行 `tools/release_audit.py` 载荷审计。

校验只读文件，不启动游戏窗口、不模拟按键、不抢前台。交互菜单另提供
`[m]`（预生成/核验 `media-stage`）、`[d]`（环境与 `release_audit --repo-scan`
隐私审计）、`[n]`（Windows Low-IL 修复）、`[r]`（RayBurst 配置/检测）与
`[c]`（默认配置编辑）。

底层 Godot 导入/导出经 `tools/run_godot_headless.py` 包装，三端打包完成后
还会自动运行 `tools/release_audit.py`。因此成功的 Windows/Android/iOS
日志末尾应出现 `RELEASE_AUDIT_OK files=... bytes=... archives=... hashed=...`；
出现 `RELEASE_AUDIT_FAIL` 时即使文件已生成也不得发布。

Windows/Android 实际构建还会生成 `target/debug/media-raw.exe` 并以运行时
同款解码器输出 RGBA 像素；媒体 stage 的严格 T=0 校验以此为准。
TUI 只复用 `work/out/delta/<version>/delta-report.json` 中
`schema=wolf-lossless-media-v2` 对应的 `media-src`；旧 Mode 1 staging
缺少该 schema，会被忽略并重新生成。

## 5. 与底层脚本的关系

| profile | 底层命令 |
| --- | --- |
| `cli` | `bash tools/package.sh --version V ...` |
| `playable` | `bash tools/package-playable.sh --version V --data-root DIR ...` |
| `godot` | `bash tools/package-godot.sh --version V --data-root DIR [--delta-src ...] [--template ...] ...` |
| `android` | `bash tools/package-android.sh --version V --data-root DIR [--delta-src ...] [--template ...] ...` |
| `ios` | `python tools/package/ios_actions.py --version V ...` + `bash tools/inject-ios-data.sh <engine-ipa> <Data> --out ... [--font ...] [--skip-build]` |
| `ios-inject` | `bash tools/inject-ios-data.sh <ipa> <Data> --out ... [--font ...] [--skip-build]` |

因此底层脚本新增选项时，应同步在 `tools/package_tui.py` 的
`build_commands()` 中透传；产物校验路径集中在 `archive_specs()`。

## 6. 限制

- `all` 的 `--dry-run` 只打印完整命令计划，不逐个执行底层 dry-run，以免
  重复扫描 175 MB 数据；需要脚本级预检时请单独运行对应 profile。
- `windows-all --dry-run` 会依次执行两个底层脚本的原生 dry-run，属于真实
  预检；只想看命令计划时用 `--profile all --dry-run`。
- `ios` 实跑需要可解析的 GitHub 仓库与具备 Actions 写权限的凭据（或
  `--ios-run-id` 复用已完成 run）以及网络；不要求本机 macOS/Xcode。
  无网络/凭据时可 `--dry-run`，或用 `ios-inject` 手动兜底。
- `tools/package-ios.sh` 只在 Actions 的 `macos-latest` runner（或维护者
  本机诊断）中作为底层导出脚本使用，不是 TUI `ios` 路径；本工具不创建
  tag/Release，也不会上传发布资产。
- `all` 的 iOS 阶段优先复用同轮 `godot` 产出的
  `work/out/dist/godot/<version>/Data`；单独运行 `ios` 时需该目录已存在，
  或通过 `--data-root` 指定含 `media.pak` 的 Data。
- 本工具不管理 GitHub Release、tag 或上传，只负责本地打包与校验。
