# 打包控制台（TUI / CLI）

> **本轮 0.2.0 范围（2026-12-31）**　本轮先行交付 Windows x64 ZIP 与 NSIS、Android arm64-v8a 正式签名 Release APK、iOS arm64 注入 Data 后的 full IPA；Linux x86_64（AppImage 与 `tar.gz`）因本机 Docker Desktop 暂不可用而暂缓。三端真实候选已构建并通过只读复验，设备验收尚未完成，发布闸门尚未获得授权。
>
> `release` 保留 Windows、Android、iOS 三端流程，`release-all` 保留五端组合。新增 `release-four` 作为四端流程（Linux 恢复后使用）。它在 Windows 上先严格复验本地同源 Linux，再执行三端流程，最后严格复验四端。交互主菜单按 `5` 进入四端流程，直接回车仍进入三端流程。

`tools/package_tui.py` 是纯 Rust `wolf-shell` 五端打包脚本的统一入口。控制台核心只用 Python 3.9+ 标准库（若已安装 `rich` 则自动启用彩色仪表盘，缺失时降级为纯文本）；真正的构建、媒体打包、NSIS 与签名仍由底层脚本完成。`windows` / `android` / `media-stage` 的统一无损媒体流程（VP8L + WOLFDLT1 v2）会调用 Pillow，因此这些 profile 要求当前 Python 解释器已安装 Pillow。

当前按用户安排，先完成 M12–M17 的开发、检查和复核，再统一准备候选包与整体验收，各阶段不单独询问打包。以下实际构建命令用于统一验收阶段的操作说明；开发阶段仅运行 `--dry-run`、合成测试及已有产物的只读审计。M16 没有冻结候选包或给出最低系统、设备恢复及性能验收结论。

iOS 的 engine-only IPA 由 GitHub Actions 的 `.github/workflows/ios-shell-unsigned.yml` 在 `macos-15` 上构建，TUI 只负责触发/下载并在本地通过 `tools/package/ios_inject_data.py` 注入 Data；本机不需要安装 macOS、Xcode 或 iOS 工具链。

> **历史 Godot 流水线归档**：原 Godot 4.7.2 / `wolf-gdext` 相关 profile（`godot`、`playable`、`windows-all`）与脚本（`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`ios-unsigned.yml` 等）已于 Wave 1（`b8a6592`）从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。

`package_tui.bat` 探测解释器的顺序为：`PYTHON_BIN`（支持带引号及 `.bat`/`.cmd` 封装器）→ `py -3` → `python` → `python3`，优先选中 Python 3.9+ 且已安装 Pillow 的解释器，缺失 Pillow 时再回退到任意 Python 3.9+；TUI 会把同一个解释器通过 `PYTHON_BIN` / `PYTHON` 传给底层脚本。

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

无参数进入交互菜单；菜单显示 Git 分支/状态、Python/Pillow、Bash、NSIS、Android SDK/JDK/NDK 与 `aarch64-linux-android` Rust 目标、Android 正式签名 keystore 配置状态、GitHub Actions 就绪度、RayBurst 下载器状态、iOS 字体、数据根、`WOLFDLT1` 媒体 v2 staging 与 `media.pak` 缓存状态、以及本地候选 iOS engine-only IPA。

显式指定解释器时可设 `PYTHON_BIN=<python.exe>`。`package_tui.bat` 在携带 CLI 参数或非 0 退出时暂停以便查看结果，交互菜单按 `q` 正常退出时直接关闭窗口；加 `--no-pause` 可始终关闭暂停。

## 2. Profile 与宏

| profile / 宏 | 产物 | 前置条件 |
| --- | --- | --- |
| `windows` | `work/out/dist/shell/<version>/`（单文件 `Imouto Life.exe`、流式 ZIP `ImoutoLife-<version>-shell-windows-amd64.zip`、可选 `-setup.exe`、`SHA256SUMS.txt`） | Rust、Pillow、`work/Data`（NSIS 可选） |
| `android` | `work/out/dist/shell-android/<version>/ImoutoLife-<version>-shell-android-arm64.apk` + `SHA256SUMS.txt`（**纯 release 正式签名**，无 debug 包） | JDK 17/21、Android SDK（含 `apksigner`）、NDK、`aarch64-linux-android`、Pillow、`work/Data`、正式 release keystore |
| `ios` | `work/out/dist/shell-ios/<version>/ImoutoLife-<version>-shell-ios-arm64-full.ipa` + `SHA256SUMS.txt`（可重签 full IPA） | GitHub 仓库 + Actions 写权限凭据 + 网络；含 `media.pak` 的 Data；可选 iOS 字体；**不需要 macOS/Xcode** |
| `ios-inject` | 指定输出 IPA（手动兜底） | engine-only IPA（`ImoutoLife-*-shell-ios-arm64-unsigned.ipa`）、含 `media.pak` 的 Data |
| `macos` | `work/out/dist/macos-shell/<version>/<build-number>-<sign-mode>/` 内的 `.app`、DMG、回执和校验和 | macOS Apple Silicon 原生工具链、可信 Data；签名及公证按所选模式配置 |
| `linux` | `work/out/dist/linux-shell/<完整提交>/<version>/` 内的 AppImage、tar.gz、回执和校验和 | Linux x86_64 原生工具链、可信 appimagetool、runtime、Data 与零售系统档 |
| `media-stage` | `work/out/delta/shell-<version>/media-src` + `delta-report.json` | `media-raw`、Pillow、`work/Data` |
| `cli` | `work/out/dist/<version>/` 诊断 CLI 包（不含游戏数据） | Rust 工具链 |
| `release` | 宏：依次执行 `("windows", "android", "ios")`，跨端复用本地无损 `media.pak` 缓存并自动执行 `--verify` / `release_audit.py` | 同三端 profile |
| `all` | 宏：依次执行 `("cli", "windows", "android", "ios")` | 同各 profile |
| `release-four` | 四端宏：先在 Windows 严格复验本地同源 Linux，再执行 `release`，最后严格复验 Windows、Android、iOS、Linux | Windows 主机、三端构建条件、同提交同版本的 Linux 候选或本机审计镜像 |
| `release-all` | 五端组合：先严格核对本地同步的 macOS/Linux 包，再执行原 `release`，最后严格核对五端 | Windows 主机、原三端构建条件、同提交同版本的完整 macOS/Linux 候选及可信输入 |
| `verify` | 不构建，校验已有产物（含 PE/ZIP/SHA-256 与 `release_audit.py`） | Python 标准库 |

### 2.1 跨端无损媒体缓存复用

`release`、`release-four`、`release-all` 和 `all` 宏运行期间，TUI 会优先复用本地已校验的 `WOLFDLT1` v2 staging（`work/out/delta/shell-<version>/media-src`，要求 `delta-report.json` 中 `schema=wolf-lossless-media-v2`）以及同版本产出的 `media.pak` 缓存（例如 `windows` 生成后自动传给 `android` 的 `--media-pak` 和 `ios` 注入阶段），避免重复编码媒体。传入 `--force` 时强制重建，不复用已有 `media.pak`。

### 2.2 Android 纯 release 正式签名

`android` profile 直接调用 `bash tools/package-shell-android.sh --release`，**不再提供 debug 构建**（底层脚本传入 `--debug` 会以非 0 退出码拒绝）。签名凭据从环境变量（`IMOUTO_KEYSTORE_FILE`、`IMOUTO_KEY_ALIAS`、`IMOUTO_KEYSTORE_PASSWORD` / `IMOUTO_KEY_PASSWORD`）读取，TUI 不保存也不打印任何口令；环境仪表盘只显示 keystore 配置是否存在。

### 2.3 iOS Actions + 流式 Data 注入链路

1. 调用 `tools/package/ios_actions.py` 触发 `.github/workflows/ios-shell-unsigned.yml`，传入 `version`、`request_id`、`expected_sha` 和 `build_number`。工作流在 `macos-15` 上核对提交，构建静态库与 XcodeGen 宿主，执行 `release_audit.py --platform ios-shell`，上传内部 engine-only IPA artifact。
2. 轮询该 run 直到 `success`（失败时列出失败步骤），校验 artifact digest、`SHA256SUMS.txt` 与 ZIP CRC 后下载到：
   `work/out/ios-actions/ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa`。
3. 调用 `tools/package/ios_inject_data.py`（纯 Python 流式注入，`media.pak` 及已压缩媒体采用 `ZIP_STORED`，拒绝本地 `SaveData*.sav`），与自动探测的 `work/out/ios-fonts/NotoSansCJKsc-Bold.otf` 注入 engine-only IPA，生成可重签 full IPA 并写入同目录 `SHA256SUMS.txt`。

凭据按 `GH_TOKEN` → `GITHUB_TOKEN` → `work/out/github_token.txt` → `gh auth token` → `git credential fill` 顺序自动尝试；helper 只用 Python 标准库，不依赖本机 `gh`、`jq` 或 `unzip`。`--ios-ref` 指定触发 workflow 的分支/标签（默认当前分支），`--ios-run-id N` 复用已有 run 只下载不触发。

### 2.4 RayBurst 加速下载

`ios_actions.py` 下载 GitHub Actions artifact 时优先使用本机 RayBurst（仅允许回环地址 `127.0.0.1` / `localhost` / `::1`）：

1. 若探测到 Aria2 JSON-RPC（默认 `127.0.0.1:29100`）可用，优先通过 RPC 下载；
2. 否则走 RayBurst Extension API（默认 `127.0.0.1:29110`）的 `/add` + `/tasks`；
3. 任何配置缺失、不可达、取消、超时或下载失败都会打印告警并自动回退内置 HTTP 下载。

配置优先级从低到高：RayBurst 桌面端 `config.json`（密钥永不打印）→ 未跟踪的 `work/out/rayburst.json`（菜单 `[r]` 可写入，当前用户可读）→ `RAYBURST_*` / `LWSMF_RAYBURST_*` 环境变量 → helper 参数 `--rayburst-port` / `--rayburst-rpc-port` / `--rayburst-dir`。`--no-rayburst` 可强制使用内置 HTTP。

### 2.5 四端、macOS、Linux 与五端组合

`macos`、`linux` 分别在对应原生主机调用独立打包脚本。macOS 使用 `--macos-build-number N`、`--macos-sign unsigned|ad-hoc|developer-id`；`--macos-notarize` 要求 `developer-id`，实际执行时会向 Apple 提交。Linux 使用 `--linux-appimagetool TOOL`、`--linux-runtime-file FILE`，也接受 `--appimagetool`、`--runtime-file`。复用二进制用 `--linux-binary FILE`（或 `--linux-bin`），必须保留相邻可信 `build.json`。工具和 runtime 也可由 `APPIMAGETOOL`、`APPIMAGETOOL_RUNTIME_FILE` 指定。

Linux 也接受 `IMOUTO_LINUX_BINARY` 指定可信程序；显式 `--linux-binary` 优先。预检、打包及严格审计使用同一路径，指定可信程序时复用该程序并跳过本地编译。路径失效会在打包前停止；程序必须保留相邻的可信 `build.json`。

Windows 打包默认拒绝覆盖已有输出目录或安装包，需显式 `--force`；覆盖前始终扫描玩家存档、备份和非零售 `System.sav`，发现即停止。TUI 预检对 Windows 与 Android 输出执行同样检查。

`release`、`all` 继续使用原三端语义。`release-four` 只在 Windows 上运行，本轮 Linux 恢复后使用。它先严格复验本地同源 Linux，再执行 `release`，最后严格复验四端。已有 Linux 包、来源或审计镜像的严格预审失败会在三端构建之前停止。`release-all` 继续保留五端流程。宏不会替代原生主机的构建、签名或运行测试。

Linux 严格审计可以用环境变量 `IMOUTO_LINUX_AUDIT_IMAGE` 指向本机预先准备的镜像。审计使用 `unsquashfs` 做断网只读检查，镜像必须在运行前准备好。该检查只读取镜像，不下载文件，也不启动 Linux 构建。

`--verify-only` 必须与具体产物 profile 或宏同用，严格复验所选平台，不申请构建号、不构建、不派发 Actions，不能与 `--dry-run` 同用。它与兼容保留的 `--profile verify` 行为不同：后者按旧入口检查已有产物。Linux 严格审计需要外部可信 runtime、二进制及来源、Data 和固定零售种子；仅有包自身的校验和不够。macOS 审计同时约束预期版本、完整来源、构建号、签名模式和回执。

## 3. 常用命令

```bash
# 查看 profile 与宏
py -3 tools/package_tui.py --list

# 只打印计划与预检（不构建、不复制大文件）
py -3 tools/package_tui.py --profile release --dry-run
py -3 tools/package_tui.py --profile windows --dry-run
py -3 tools/package_tui.py --profile android --dry-run
py -3 tools/package_tui.py --profile ios --dry-run
py -3 tools/package_tui.py --profile macos --dry-run
py -3 tools/package_tui.py --profile linux --dry-run
py -3 tools/package_tui.py --profile release-all --dry-run

# 三端正式打包（windows + android + ios）
py -3 tools/package_tui.py --profile release --yes

# 四端正式打包（Linux 恢复后使用）。Windows 先复验同源 Linux，完成三端后再复验四端
IMOUTO_LINUX_AUDIT_IMAGE=work/out/trusted/linux-audit-image \
  py -3 tools/package_tui.py --profile release-four --version 0.2.0 --yes

# 构建单个渠道并校验
py -3 tools/package_tui.py --profile windows --skip-build --yes --verify
py -3 tools/package_tui.py --profile android --verify --yes

# 复用已完成的 iOS Actions run（不重新触发构建）
py -3 tools/package_tui.py --profile ios --ios-run-id 123456789 --yes

# 手动兜底：向现有 engine-only shell IPA 注入 Data
py -3 tools/package_tui.py --profile ios-inject \
  --ios-ipa work/out/ios-actions/ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa \
  --ios-out work/out/dist/shell-ios/0.1.5/ImoutoLife-0.1.5-shell-ios-arm64-full.ipa \
  --ios-font work/out/ios-fonts/NotoSansCJKsc-Bold.otf \
  --yes

# 只校验现有产物
py -3 tools/package_tui.py --profile verify

# 严格只读复验四端。Linux 镜像必须预先准备
IMOUTO_LINUX_AUDIT_IMAGE=work/out/trusted/linux-audit-image \
  py -3 tools/package_tui.py --profile release-four --version 0.2.0 --verify-only

# 严格只读复验五端，需要同批完整候选及可信输入
py -3 tools/package_tui.py --profile release-all --verify-only \
  --linux-runtime-file work/out/trusted/linux-runtime \
  --linux-binary work/out/trusted/wolf-shell
```

非交互环境执行实际打包必须带 `--yes`。`--dry-run` 不需要确认。

## 4. 日志与校验

### 候选包清单

统一入口以完整 Git SHA 和指定版本规划构建。正式执行前需提交构建输入的改动。预检 `--dry-run` 允许查看未提交改动下的计划，不占用构建号。Windows、Android、iOS 分别从本机已有记录的最高构建号向上分配，初始下限为 105。Android 和 iOS 的显式构建号也必须递增。

每个平台通过包内核对后，入口原子更新 `work/out/build-manifests/<版本>/<批次>.json`，记录资源摘要、平台字体、架构、构建号及文件 SHA-256。请保留这些本地清单，换构建机时一并迁移。`verify` 会按同版本各平台的最新记录重新读包，检查源码、资源和包体是否一致。手动运行底层脚本生成的无清单包不能直接用作候选包。

上述本机构建号与 `build-manifests` 清单目前覆盖 Windows、Android、iOS。macOS/Linux 使用独立脚本的构建身份、回执及完整 SHA 校验和，经统一入口联通严格审计；它们尚未写入原三端清单 schema。macOS 未指定构建号时沿用原生脚本推导规则。

继续 iOS 构建时请保留 `work/out/ios-actions/runs/<运行 ID>.json`、下载后的 IPA 和同名 `.ipa.json`。同分支的其他运行不能代替原请求。清单与构建检查通过后仍需完成[资产核对](ASSETS.md)、实机验收和发布审批。

每次实际执行都会写入：

```text
work/out/package-logs/<YYYYmmdd-HHMMSS>-<profile>.log
```

日志同时回显到终端，`work/` 已被 git 忽略。

`--verify` / `profile verify` 与各组合宏结束时自动检查：

- 预期文件是否存在、是否为空；
- Windows `.exe` 是否为有效 PE AMD64；Setup 可执行文件额外检查是否误带 Low Mandatory Level；
- Android `.apk` 与 iOS `.ipa` 是否为有效 ZIP 容器；
- `checksums.txt` / `SHA256SUMS.txt` 能否解析、路径是否逃逸、SHA-256 是否一致；
- 对已存在的四端产物联动执行 `tools/release_audit.py`（检查 `*.wolf`、`*.keystore`、`*.jks`、`*.p12`、`*.mobileprovision`、`.sav.*`、`_bg_resume.sav`、PE AMD64 / ELF64 AArch64 / Mach-O arm64 与禁止上传 engine-only IPA 规则）。

校验只读文件，不启动游戏窗口、不抢前台。成功时日志末尾应出现 `RELEASE_AUDIT_OK`；出现 `RELEASE_AUDIT_FAIL` 时不得发布。

## 5. 与底层脚本的关系

| profile | 底层命令 |
| --- | --- |
| `windows` | `bash tools/package-shell.sh --version V --data-root DIR [--pack-media] [--delta-src ...] [--nsis] [--skip-build] [--dry-run]` |
| `android` | `bash tools/package-shell-android.sh --version V --data-root DIR --release --out-dir work/out/dist/shell-android/V [--media-pak ... \| --delta-src ...] [--skip-build] [--dry-run]` |
| `ios` | `python tools/package/ios_actions.py --version V --engine-out ...` + `python tools/package/ios_inject_data.py <engine-ipa> <Data> --out ... [--font ...] [--force]` |
| `ios-inject` | `python tools/package/ios_inject_data.py <ipa> <Data> --out ... [--font ...] [--force]` |
| `macos` | `bash tools/package-shell-macos.sh --version V --data-root DIR [--build-number N] [--sign MODE] [--notarize] [--skip-build] [--dry-run]` |
| `linux` | `bash tools/package-shell-linux.sh --version V --data-root DIR --appimagetool TOOL --runtime-file FILE [--bin FILE] [--skip-build] [--dry-run]` |
| `media-stage` | `python tools/package/delta_media.py ...` |
| `cli` | `bash tools/package.sh --version V [--skip-build]` |

## 6. 限制

- `release`、`release-four` / `all` 的 `--dry-run` 只打印完整命令计划，不逐个重复扫描 175 MB 数据；需要脚本级预检时请单独运行对应 profile。
- `ios` 实跑需要可解析的 GitHub 仓库与具备 Actions 写权限的凭据（或 `--ios-run-id` 复用已完成 run）以及网络；不要求本机 macOS/Xcode。
- `release-four` 的 Linux 严格审计需要预先准备的 `IMOUTO_LINUX_AUDIT_IMAGE` 镜像。该路径只用于断网只读 `unsquashfs` 检查，工具不会下载镜像或启动 Linux 构建。Linux 本轮因本机 Docker Desktop 暂不可用而暂缓。
- `tools/package-shell-ios.sh` 只在 Actions 的 `macos-15` runner（或维护者本机 macOS 诊断）中使用；本工具不创建 tag/Release，也不上传任何发布资产。
- `ios-actions` 下载的 engine-only IPA 仅供本地注入 Data，**禁止**上传到 GitHub Release 或任何面向用户的发布资产。
