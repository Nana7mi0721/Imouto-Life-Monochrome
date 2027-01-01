# 发布打包（M4-PACKAGE）

把 Rust 重写版构建成一个可分发的目录 `dist/<version>/cli/`（六端正式产物统一归档于顶层 gitignored `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`），包含可执行文件、
用户 README、Windows 启动器与校验和。**不打包、不提交游戏数据**（`work/Data`、`dist/`、`.exe`
都在 `.gitignore` 中）。

> **打包入口现状（`0.2.0` 开发主干）**：纯 Rust `wolf-shell` 已有六端（含 HarmonyOS NEXT）开发与打包入口。最新已发布的 GitHub Release 仍为 `v0.1.5`；当前 `master` 为 `0.2.0` 开发主干，真实候选冻结与发布闸门均需单独确认。
> - Windows：`tools/package-shell.sh`（单文件便携流式 ZIP，`media.pak` `ZIP_STORED`，可选 `--nsis` 安装包，`tools/package/render_nsis.py` 渲染 NSIS 模板，PE AMD64 校验）
> - Android：`tools/package-shell-android.sh`（**纯 release** `:app:assembleRelease`，强制正式签名并经 `apksigner` SHA-256 校验，ELF64 AArch64 校验）
> - iOS：`.github/workflows/ios-shell-unsigned.yml`（engine-only 内部 artifact，**禁止**上传 Release）+ `tools/package/ios_inject_data.py` / `tools/inject-ios-data.sh`（流式注入，`media.pak` `ZIP_STORED`，对外仅发可重签 full IPA）
> - HarmonyOS NEXT：`tools/build-shell-ohos.sh --build-unsigned-hap --profile release-dist`（产出 arm64 未签名 HAP），经 `tools/release_audit.py --platform ohos-shell --ohos-hap <path>` 与 `artifact_verify.verify_ohos_hap` 审计校验
> - macOS：原生 `tools/build-shell-macos.sh` + `tools/package-shell-macos.sh`（Apple Silicon `.app`/DMG）；另有无 Mac 链路 `.github/workflows/macos-shell-build.yml` + `tools/package/macos_actions.py`（Actions 编译 + 本地离线组装 unsigned `.app.zip`）
> - Linux/SteamOS：原生 `tools/build-shell-linux.sh` + `tools/package-shell-linux.sh`（x86_64 AppImage/`tar.gz`）；另有 `.github/workflows/linux-shell-build.yml` + `tools/package/linux_actions.py`（Actions 编译 GTK-free 二进制 + 本地 `tools/package/linux-packager/` 极简 Docker 封装 AppImage/`tar.gz`）
>
> 原 Godot 4.7.2 / `wolf-gdext` 脚本与模板（`build-godot*.sh`、`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`smoke-godot.sh`、`GODOT_TEMPLATE.md`、`ios-unsigned.yml` 等）已于 Wave 1（`b8a6592`）从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。本文 §8.7–§8.20 保留为历史 0.1.0–0.1.5 Godot 时期出货记录。
> 本文 §1–§7 的 `wolf-cli.exe` / `tools/package.sh` / `tools/package-playable.sh` 属 **legacy playable 与诊断线**，只用于开发验证，不是出货产物。
> 发布闸门：未经用户当轮明示授权，不得创建/推送 `v*` tag、创建或编辑 GitHub Release、上传任何发布资产。

## 1. 一键打包

需要交互菜单或统一选择六端（含 HarmonyOS NEXT）渠道时，优先使用打包控制台：

```bash
py -3 tools/package_tui.py                                  # 交互菜单（Windows / macOS / Linux）
py -3 tools/package_tui.py --matrix                         # 查看六端就绪度与产物矩阵
py -3 tools/package_tui.py --list                           # 查看 profile 与宏
py -3 tools/package_tui.py --profile release-six --dry-run  # 六端组合（支持 --platforms 子集）
py -3 tools/package_tui.py --profile release --dry-run      # 三端（windows / android / ios）
py -3 tools/package_tui.py --profile windows --dry-run
py -3 tools/package_tui.py --profile android --dry-run
py -3 tools/package_tui.py --profile ohos --dry-run
py -3 tools/package_tui.py --profile ios --dry-run
py -3 tools/package_tui.py --profile linux-ci --dry-run
py -3 tools/package_tui.py --profile macos-ci --dry-run
py -3 tools/package_tui.py --profile macos --dry-run
py -3 tools/package_tui.py --profile linux --dry-run
py -3 tools/package_tui.py --profile release-all --dry-run
```

它只是现有脚本的统一入口（薄外观 `tools/package_tui.py` + `tools/package/tui/` 10 模块），说明见 [PACKAGE_TUI.md](PACKAGE_TUI.md)。
非 Windows 环境把 `py -3` 换成 `python3`。
`release` 和 `all` 保持原三端含义；`release-six` 覆盖六端（`windows` / `android` / `ios` / `ohos` / `linux-ci` / `macos-ci`），支持 `--platforms` 子集与 `--reuse-latest`；`release-all` 在 Windows 上先严格核对已同步的同提交原生 macOS/Linux 候选，再执行原三端并最终严格核对。`--profile <单端或宏> --verify-only` 只复验现有包，不申请构建号或派发 Actions，不能与 `--dry-run` 同用。
iOS 默认由 TUI 触发 GitHub Actions 的 `.github/workflows/ios-shell-unsigned.yml`（在 `macos-15` 上构建纯 Rust `wolf-shell` engine-only IPA），下载后在本地经 `tools/package/ios_inject_data.py` 注入 Data；不需要本机 macOS/Xcode。`tools/package-shell-ios.sh` 仅作为 Actions runner 或维护者本机 macOS 诊断的底层脚本。注入结果必须经 `tools/release_audit.py` 审计，且**只允许把 full IPA 作为发布资产**。
下面的命令仍可直接单独使用。

msys / git-bash（推荐）：

```bash
cd "$(git rev-parse --show-toplevel)"
source tools/env.sh >/dev/null 2>&1
bash tools/package.sh                 # 构建 release 并打包到 dist/<version>/cli/
bash tools/package.sh --skip-build     # 复用已有 target/release/wolf-cli.exe
bash tools/package.sh --verify --data-root work/Data   # 打包后跑一次 verify 冒烟
```

Windows PowerShell（等价实现）：

```powershell
powershell -ExecutionPolicy Bypass -File tools/package.ps1
powershell -ExecutionPolicy Bypass -File tools/package.ps1 -Verify -DataRoot work/Data
```

两者行为一致：`cargo build --release -p wolf-cli` → 拷 `wolf-cli.exe` → 由
`tools/package/README.txt`、`tools/package/launcher.cmd` 模板渲染出 `README.txt`、
`Play-ImoutoLife.cmd`（替换 `{{VERSION}}` / `{{BUILT}}`）→ 生成 `checksums.txt`。

版本号默认取根 `Cargo.toml` 的 `[workspace.package] version`，可用 `--version` / `-Version` 覆盖。
输出根默认 `dist`（CLI 落盘于 `dist/<version>/cli/`），可用 `--out-root` / `-OutRoot` 覆盖。

## 2. 产物结构

```
dist/<version>/cli/
  wolf-cli.exe           # release 构建（约 3-8 MB），单文件运行
  README.txt             # 面向用户的说明（数据准备、启动、诊断命令、校验）
  Play-ImoutoLife.cmd    # 双击启动器，自动定位数据根
  checksums.txt          # 各文件 SHA-256，格式 "<hash>  <name>"（sha256sum -c 可用）
```

这些文件全部位于 `dist/` 下，天然被 git 忽略；`tools/**` 与 `docs/release/PACKAGING.md` 才是
需要检查/提交的源文件。

## 3. 数据根解析（启动器与 wolf-cli 的一致性）

`wolf-cli` 的数据根解析顺序（`default_root()`）：`--root/-r` 参数 > 环境变量
`WOLF_DATA_ROOT` > 默认 `work/Data`。数据根必须是**解包后的目录**，含 `BasicData/` 与
`MapData/`（BGM/SE/图片/字体都在其下）。运行时**不能**直接挂 `Data.wolf` 原始包；
`--wolf` 仅用于 `verify` 逐字节比对。

`Play-ImoutoLife.cmd` 在调用 `wolf-cli.exe play` 前按同样思路定位数据根：

1. 第一个命令行参数（可带引号的路径）；
2. 环境变量 `WOLF_DATA_ROOT`；
3. 启动器同目录下的 `Data\`（存在 `Data\BasicData` 时）。

找到后执行 `wolf-cli.exe play --root "<数据根>" <其余参数...>`。窗口 1024x576；
方向键移动，Enter/Z 或鼠标确定，F12 重启；追加 `--audio` 播放 BGM/SE（无音频设备时
自动静音）。找不到数据根时给出提示并以退出码 2 结束。

## 4. 字体

`font_paths()` 的查找顺序：`Game.dat` 的 `font_main`（"Microsoft Yahei UI Bold"）→
内置字体常量 `BUNDLED_FONT_NAMES`（在 `<root>/Fonts`、`<root>`、安装目录搜索）→
其它 `*.ttf/otf/ttc`。Windows 通常自带 `msyhbd.ttc`；缺失时回退到数据目录/安装目录内
附带字体。发布包不额外内嵌字体。

Android 不读取上述 Windows 或原版日文字体，而是在打包时保留子集 `Lolita.ttf` 并使用设备系统 CJK 回退字体。`tools/package-shell-android.sh` 的 APK 数据暂存会排除原版 `◆GenJyuuGothicX-P-Bold.ttf` 与 `07やさしさゴシックボールド.ttf`；`tools/release_audit.py` 也会拒绝 APK 中残留这两个字体。公共 release manifest 与 Windows 发行包不受影响。

## 5. 验收（本任务执行记录）

```bash
source tools/env.sh >/dev/null 2>&1
bash tools/package.sh            # 期望：cargo build --release exit 0，打印 dist 列表
ls -l dist/<version>/cli/        # 期望：wolf-cli.exe README.txt Play-ImoutoLife.cmd checksums.txt
```

打包脚本只新增文件、不触碰 `src/` 与测试；如需回归验证，另跑
`cargo test -q --workspace`、`WOLF_DATA_ROOT="$PWD/work/Data" cargo test -q --workspace` 与
`wolf-cli verify`。

## 6. 常见坑

- `*.exe` 与 `work/` 都被 git 忽略，dist 产物不会误提交；提交前 `git status` 确认只含预期脚本与文档。
- 用 PowerShell 5.1 读 UTF-8 模板时务必显式按 UTF-8 读取（脚本已用
  `[System.IO.File]::ReadAllText(..., UTF8)`），否则中文 README 会乱码。
- 启动器 `.cmd` 以无 BOM 写回（BOM 会破坏 `@echo off` 首行）；模板本身为 CRLF。
- 数据根必须是解包目录，不是 `Data.wolf`；`play` 不接受 `.wolf`。
- 不改 `game.rs`/`tilemap.rs` 等范围外文件；本任务是纯打包交付物。

## 7. 可双击游玩的完整发布包（Playable Package）

> **legacy playable 线**：本节产物（`wolf-launcher` + `runtime\wolf-cli.exe`）只用于
> 本机验证与复现，不再作为对外发布物；出货包走 §8 的 Godot 导出线。

前面的 `tools/package.sh` / `package.ps1` 是诊断包：只有一个 CLI 和 .cmd 启动器，
不带游戏数据，适合开发验证。面向“像正常游戏一样双击 exe 就能玩”的交付使用：

```bash
cd "$(git rev-parse --show-toplevel)"
bash tools/package-playable.sh \
  --out-dir "work/out/playable/Imouto Life" \
  --zip-dir dist
```

产物结构：

```text
work/out/playable/Imouto Life\
  Imouto Life.exe        # GUI 启动器，双击即启动，无控制台黑窗
  runtime\wolf-cli.exe   # Rust 引擎（release 构建）
  Data\                  # 完整解包游戏数据（约 178 MB，不含本地编号存档）
  README.txt             # 中文游玩说明
  checksums.txt          # 启动器/引擎/README 的 SHA-256
```

启动器是 `crates/wolf-launcher`（std-only，无外部依赖）：定位同目录 `Data\BasicData`
与 `runtime\wolf-cli.exe`，以 `play --root <Data> --audio` 启动引擎，并用 Windows
`CREATE_NO_WINDOW` 隐藏控制台；引擎 stdout/stderr 写入同目录 `game-log.txt`，启动失败
弹 MessageBox 并写 `launcher-error.log`。额外参数会原样转发，例如
`Imouto Life.exe --load-save "<你的存档路径>"`。

脚本选项：`--skip-build`、`--no-zip`、`--force`（替换已有输出目录）、`--data-root`。
`--force` 只会删除 `work/out/` 下的目录，避免误删。

递归复制 Data 时会剔除整个 `Save/` 子树，然后在包内重建 `Data/Save/`，只放入一个
干净的 `System.sav`。来源优先为 `work/out/retail_saves/System.sav`；若不存在，再使用
`<data-root>/Save/System.sav` 并打印来源、SHA-256 与 fallback 警告。两者都不存在时
脚本失败。因此发布包
**不含任何本地编号存档（SaveData*.sav），只含干净的 System.sav 模板**。

可用 `--system-save FILE` 显式指定模板，或用 `--dry-run` 只检查数据源并打印过滤计划，
不会构建、复制约 178 MB 数据或创建输出目录；它不是完整发布预检。

## 8. 纯 Rust `wolf-shell` 三端正式发布包

候选包由[统一入口](PACKAGE_TUI.md#候选包清单)规划并登记构建身份。下文底层命令用于单项调试。Windows ZIP 使用程序旁的 `Data/Save/`，NSIS 通过安装目录里的 `.imouto-installed` 标记改用 `%LOCALAPPDATA%\ImoutoLifeMonochrome\Save\`。旧目录的首次迁移与同级备份位置见[玩家指南](../../PLAYER_GUIDE.md#51-各平台存档位置与升级卸载影响)。

自纯 Rust 9-crate 架构（`wolf-shell`）落地后，三端正式打包入口统一如下（`tools/package_tui.py --profile release` 串联三端并复用本地无损 `media.pak` 缓存）：

1. **Windows**（`tools/package-shell.sh`）：
   - 单文件 `Imouto Life.exe`（`target/release-dist/wolf-shell.exe`，含内嵌图标、简体中文版本资源与 `PerMonitorV2` 清单），流式打包 `ImoutoLife-<version>-shell-windows-amd64.zip`（`media.pak` 使用 `ZIP_STORED`），可选 `--nsis` 生成安装器，并校验 PE AMD64 头与 `SHA256SUMS.txt`。
   - 示例：`bash tools/package-shell.sh --pack-media --nsis`（`--dry-run` 仅打印计划）。
2. **Android**（`tools/package-shell-android.sh`）：
   - **纯 release 模式**（`:app:assembleRelease`）；传入 `--debug` 直接以非 0 退出码拒绝。
   - 强制要求正式签名凭据：`--keystore` / `IMOUTO_KEYSTORE_FILE`、`--ks-user` / `IMOUTO_KEY_ALIAS`、`IMOUTO_KEYSTORE_PASSWORD` 或 `--ks-pass-file <file>`（已移除明文 `--ks-pass` CLI 参数）。
   - 产出 `dist/<version>/android/ImoutoLife-<version>-shell-android-arm64.apk`，经 `apksigner` 校验签名证书 SHA-256（默认 `568b54bb…d36f`）、校验 `libwolf_shell.so` 为 ELF64 AArch64、`media.pak` 通过 `noCompress += listOf("pak")` 零拷贝直读，并包含 API 28+ `values-v28/themes.xml` 刘海屏 `shortEdges` 适配。
3. **iOS**（`.github/workflows/ios-shell-unsigned.yml` + `tools/package/ios_inject_data.py`）：
   - CI 在 `macos-15` 上通过 XcodeGen + `tools/build-shell-ios.sh --profile release-dist` + `tools/package-shell-ios.sh` 产出不含 Data 的 engine-only IPA（**仅内部 CI artifact，禁止上传 Release**）。
   - 本地经 `tools/package/ios_inject_data.py`（或 Bash 封装 `tools/inject-ios-data.sh`）流式注入 Data 与可选字体，`media.pak` 及已压缩媒体采用 `ZIP_STORED`，输出可重签 full IPA。
4. **发布审计**（`tools/release_audit.py`）：
   - 拦截 `*.wolf`、`*.keystore`、`*.jks`、`*.p12`、`*.mobileprovision`、`SaveData*.sav`、`*.sav.*`、`_bg_resume.sav`、slim/debug/engine-only IPA；
   - 校验 PE AMD64 / ELF64 AArch64 / Mach-O arm64 二进制头；
   - iOS full IPA 命名通配覆盖 `ImoutoLife-*-shell-ios-arm64-unsigned-full*.ipa`；
   - `--repo-scan` 检查仓库文本卫生。

> **历史 Godot 导出说明（已归档）**：以下 §8.1 保留共享的 `release-data.manifest` / `media.pak` / `delta_media.py` / `clean-data` 数据契约；§8.2–§8.3 与 §8.7–§8.20 为 Godot 时期（0.1.0–0.1.5）历史出货记录，对应脚本与模板（`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`smoke-godot.sh`、`GODOT_TEMPLATE.md`）已归档至本地 `work/backup/godot-legacy-c98fc04/`。

## 8.0（历史参考）Godot 时期导出结构

### 8.1 发行 Data 结构与 media.pak

`tools/package/release-data.manifest` 仍是发行包的唯一 Data 来源。当前清单为
**748 个文件 / 127,928,510 B**。打包时固定把以下 7 个媒体前缀从明文 staging
中排除，交给 `media-pack` 写入 `Data/media.pak`：

```text
Picture/  cg/  BGM/  SE/  CharaChip/  SystemFile/  BalloonBase_CafeLatte/
```

这 7 个前缀当前共 **733 个文件 / 113,002,637 B** 原始媒体。标准 profile 经
`delta_media.py` 后为 **733 个文件 / 70,907,383 B**（671 张 PNG/JPG 全部转为
完整 VP8L 或 WOLFDLT1 差分，62 条音频原字节直拷），再交给 `media-pack`
做逐条 zstd。
其余 **15 个文件 / 14,925,873 B** 保持明文：9 个 `BasicData/` 文件、
5 个已注册 `MapData/` 地图和 `◆GenJyuuGothicX-P-Bold.ttf`。最终 Data 结构为：

```text
Data\
  BasicData\                  # 9 个数据库/工程/瓦片集文件（明文）
  MapData\                    # 5 张已注册地图（明文）
  Save\System.sav             # 唯一允许的干净存档模板（明文，155,615 B）
  ◆GenJyuuGothicX-P-Bold.ttf   # 字体（明文）
  media.pak                   # Picture/cg/BGM/SE/CharaChip/SystemFile/
                              # BalloonBase_CafeLatte 的只读媒体包
```

即 **17 个文件** = 15 个明文清单文件 + `Save/System.sav` + `media.pak`。
当前清单经无损 staging 后的 payload 是 70,907,383 B，逐条 zstd 后
`media.pak` 实测 69,887,520 B；容器大小会随 Pillow/zstd 版本轻微变化，
以构建输出和 `checksums.txt` 为准。

相对完整 `work/Data` 当前排除 **619 个文件 / 55,910,216 B**（含未列入
manifest 的媒体和模板资源），其中包含：

- `MapChip/` 整目录：当前 Godot 发行路径不调用 `tile_quads()`，只画
  scenery/picture；因此 102 个瓦片图都不会进入发行包。原始 `work/Data`
  仍保留，供 `wolf-cli capture --map`、测试和未来瓦片功能使用。
- `FIcon/`、`BattleEffect/`、`Fog_BackGround/`、`SystemGraphic/`：
  当前无运行时消费路径；`BattleEffect` 仅有未注册 `Map002.mps` 和战斗模板引用。
- 3 张未注册地图（`Dungeon.mps`、`Map002.mps`、`SampleMapB.mps`）；
  只保留注册的 5 张地图。
- 未被脚本/数据库/引擎路径引用的 `Picture`、`cg`、BGM/SE、`CharaChip`
  和 `BasicData` 图标/辅助文件。

`Data/Save/` 由脚本单独注入，只允许一个 `System.sav`；所有本地
`SaveData*.sav` 都不会复制。staging 使用 `--exclude-prefix` 排除媒体前缀，
并以 `--defer-verify` 先复制明文；`media-pack` 生成 `media.pak` 后再调用
`release_data.py verify --exclude-prefix ... --extra media.pak`。校验器会拒绝
绝对路径、`..`、反斜杠、盘符、重复路径和符号链接逃逸，最终文件集合必须精确等于
“过滤后的清单 + `Save/System.sav` + `media.pak`”；任何散落的媒体文件都会作为
unexpected 失败，7 个媒体前缀目录还会被脚本显式检查必须不存在。

### 8.1.1 打包期显示文本清洗

Windows/Android/iOS 三个入口在 staging 完成后、封装 APK/IPA/ZIP 前调用：

```bash
wolf-cli clean-data --in <staging-Data> --map tools/package/text_cleanup_map.toml
```

Android 使用 `.blob` 物理文件后缀，因此追加 `--blob-suffix .blob`；清洗后再用
`android_data.py refresh-manifest` 重算 `total_bytes` 与 staging digest。
`clean-data` 只扫描 `101`/`102`/`122` 与 `150` 文本图，按精确位置和 SHA-256
应用显式规则，并自动修复奇数 `0xA1`、截断 GBK lead 两类坏字节。写回后强制
重解析并比对非目标字符串、指令统计和全部 `op250` 标签；原始 `work/Data` 不会被
修改。

三个脚本及 TUI 均提供 `--no-clean-text` 仅用于对照排查。映射表缺失、规则位置/
哈希不符或结构校验失败时打包直接中止，不生成半清洗产物。

未设置 `WOLF_CLI_BIN` 时，Windows/Android/iOS 与 `inject-ios-data.sh` 每次
staging 前都会执行增量 `cargo build -q --release -p wolf-cli`，避免复用拉取
新提交后遗留的旧二进制。`--skip-build` 会跳过该构建，但必须能在
`target/release` 找到可用的 `wolf-cli`，并通过 `clean-data --help` 快速校验；
缺失或陈旧时打包直接中止并提示去掉 `--skip-build` 或设置 `WOLF_CLI_BIN`。
Android 传入 `--no-clean-text` 时同时跳过 `refresh-manifest`，保留 staging
阶段生成的 manifest。

### 8.2 Godot 导出预设

`godot/export_presets.cfg` 的 `Windows Desktop` 预设：

- `export_filter="all_resources"`；
- include 过滤器包含 `bin/*.gdextension`；
- exclude 过滤器排除 `addons/godot_ai/*`、`tests/*`、`bin/~*`、
  `bin/*.dll` 与只用于写入 exe 图标的 `icon_windows.png`；
- `application/icon="res://icon_windows.png"`，源图从
  `work/Data/icon_windows.png` 复制到 `godot/icon_windows.png`；
  Godot 4.7.2 会把 2048×2048 PNG 自动转换成多尺寸 Windows 图标，无需预生成 ICO；
- 运行时窗口图标使用 `application/config/windows_native_icon="res://window_icon.ico"`。
  该 ICO 由 `tools/package/make_windows_icon.py` 重建，含
  16/20/24/32/40/48/64/128/256 九帧，**每一帧**都来自
  `work/Data/icon_windows.png`。它是程序/任务栏/Alt-Tab 图标，
  不得混入 inusuku 头像；NSIS 的 `tools/package/icon_windows.ico`
  使用同一套九帧。
  正常 Windows GUI 启动后，`GameView.gd` 通过 GDExtension 的
  `titlebar_icon_size()`（`GetDpiForWindow` +
  `GetSystemMetricsForDpi(SM_CXSMICON)`）取得实际物理尺寸，优先加载
  `res://icon_titlebar_{16,20,24,32,40,48}.png` 中对应的小图，再以
  `WM_SETICON ICON_SMALL` 设置标题栏；缺失对应尺寸时才回落到
  `res://icon_titlebar.png`（256×256，inusuku 头像裁切）的 Lanczos
  缩放。inusuku 只用于这一层标题栏覆盖；`ICON_BIG` 仍保持
  `icon_windows` ICO 的大帧；F4/F11 切换窗口模式后会重新应用。
  exe 文件图标仍由上面的 `application/icon` 单独控制；
- Windows 资源字段由打包脚本在导出前按本次 `--version` 临时写入
  `export_presets.cfg` 并同步给 NSIS 安装器：
  `file_version` / `product_version` 补足四段（如 `0.1.5` → `0.1.5.0`），
  `product_name` 与 `file_description` 为 `妹！生活 ～单色～ Godot`，
  公司名和版权使用当前预设中的 `Inusuku` / `Copyright (c) 2026 Inusuku`；
- Godot 4.7.2 仍会把 Windows 版本资源写成英语（美国，`0x0409`），且
  “属性 → 详细信息 → 语言”显示的是 PE 资源目录的语言 ID，改字符串字段无效。
  导出后由 `tools/package/windows_version_language.py` 把 `RT_VERSION`
  资源语言改为简体中文（`0x0804`），同步语言键和 `Translation` 项，并重算
  PE checksum；不改变文件大小或内嵌 PCK；
- 导出走 `--export-release`，PCK 内不包含开发插件、测试脚本或图标源。

`_mcp_game_helper` 仍保留在 `project.godot` 作为开发期 autoload；启用中的
`mcp_export_plugin.gd` 会在导出期间从导出的项目设置快照剥离该 autoload，结束后恢复
编辑器内存状态。因此不需要条件化或删除 `project.godot` 的 autoload，发布包通过
预设排除插件文件。

导出器实际会把 Windows GDExtension DLL 放在 exe 根目录，但 PCK 中的清单仍按
`res://bin/wolf_gdext.dll` 查找；脚本会把 DLL 重排到 `bin\wolf_gdext.dll`，
并在打包后用 SHA-256 确认它与 `godot/bin/wolf_gdext.dll` 完全一致。DLL 不再
重复写入 PCK，exe 因此比全量嵌入版本小约 6.5 MB。

### 8.3 自动校验

脚本在构建前优先自动发现 `work/out/godot-template/out/*-aggressive/windows/` 下最新且
非空的 aggressive 定制模板，并临时写入 Windows preset 的 `custom_template/release`。
模板只需编译一次，后续打包直接复用，不会重新编译。

只有找不到定制模板时才回退检查本机官方 Godot 导出模板：

```text
%APPDATA%\Godot\export_templates\<godot-version>\
  windows_release_x86_64.exe
  windows_debug_x86_64.exe
```

`--template FILE` 或 `GODOT_TEMPLATE_WINDOWS` 可显式覆盖默认模板；
`GODOT_EXPORT_TEMPLATES` 可覆盖官方模板根目录，`GODOT_BIN` 或 `--godot` 可覆盖
Godot 可执行文件。定制模板与官方模板都缺失时脚本给出目标目录和安装方式并失败；
**不会自动下载约 1.2 GB 的模板包**。官方模板回退时仍要求匹配版本的 release/debug
Windows 模板均存在。

导出后脚本会：

1. 解析内嵌 PCK，要求只有运行文件，且不含 `addons/`、`tests/`、`icon_windows.png`
   或重复的 DLL；新增 `window_icon.ico`、`icon_titlebar.png` 后当前实际为 16 个文件；
2. 把 exe 的版本资源语言改为简体中文，并复核 PE checksum 与 PCK 完整；
3. 检查 `bin\wolf_gdext.dll` 与构建 DLL 的 SHA-256 相同；
4. 以 `--exclude-prefix` 和 `--defer-verify` staging 15 个明文清单文件 +
   `Data/Save/System.sav`，并复核 `Data/Save/` 只能有 `System.sav`；
5. 标准 profile 先用 `tools/package/lossless_media.py` 生成逻辑路径不变的无损
   媒体树，再构建并调用 `target/release-dist/media-pack.exe`，从该树和同一个
   manifest 生成 `Data/media.pak`；
6. 调用 `release_data.py verify --exclude-prefix ... --extra media.pak`，要求最终
   文件集合精确为 17 个文件，并额外检查 7 个媒体前缀目录/文件都不存在；
7. 生成包内 `checksums.txt`，可用 `sha256sum -c` 复核；
   `tools/package/KEYBOARD_GUIDE.txt` 会以 CRLF 写为包内
   `按键功能指引.txt`，并同样进入校验和；
8. 校验便携 zip 可读、顶层目录正确，并生成 zip 外部 `.sha256`；
9. 如生成安装版，调用 NSIS 编译
   `ImoutoLife-<version>-windows-amd64-setup.exe`，并汇总到同目录
   `SHA256SUMS.txt`。

媒体打包器由 `tools/package-shell.sh`（以及 `tools/package-shell-android.sh`）按需构建：
`cargo build -q --profile release-dist -p wolf-format --bin media-pack`，产物固定为
`target/release-dist/media-pack.exe`。
调用接口为
`media-pack --root DIR --manifest FILE --include-prefix PREFIX ... --output FILE`，
其中 `--include-prefix` 固定重复 7 次，`--output` 为 `Data/media.pak`。

（历史备注：Godot 时期的 `run_godot_headless.py` 包装器已随 Godot 脚本一并归档至 `work/backup/godot-legacy-c98fc04/`，现行纯 Rust shell 流水线不再需要。）

统一媒体 stage 还会构建 `target/debug/media-raw.exe`，用运行时同款
`image::load_from_memory(...).to_rgba8()` 批量导出 `WOLFRAW1` RGBA。Python
打包器以这份像素为唯一基准做 JPG 无损 WebP、差分和最终 T=0 校验，避免
Pillow 与 Rust JPEG IDCT 的 0/1 通道差进入发布包。该工具只用于打包，不进入
发布产物。

三端产物在写 checksums 后还会执行 `tools/release_audit.py`：拒绝 slim/test/
debug 资产、开发插件和 engine-only IPA，检查 ZIP/APK/IPA 成员与可读文本中的
绝对路径/联系方式泄露，并复核校验和清单。Windows 还会单独审计便携 ZIP 与
NSIS 安装包。发布前可额外运行 `python tools/release_audit.py --repo-scan`
检查仓库文本；只有官方游戏联系地址在白名单内。

### 8.4 NSIS 安装版

安装脚本模板由 `tools/package-shell.sh` 内的 `write_shell_nsis_template()` 生成，再由
`tools/package/render_nsis.py` 注入实际路径、版本、发布者、版权和图标；
安装包图标来自 `tools/package/icon_windows.ico`（16/24/32/48/64/128/256）。

- 语言固定为简体中文（MUI `SimpChinese`，不显示语言选择页），使用标准
  NSIS 目录页，用户可以在向导中自由选择安装位置；
- 默认安装目录为 `$LOCALAPPDATA\Programs\妹！生活 ～单色～ Godot`；如果用户
  选择的是父目录，离开目录页时会自动追加「妹！生活 ～单色～ Godot」游戏
  文件夹，避免游戏文件直接散落在所选根目录；
- 创建开始菜单快捷方式（默认勾选），桌面快捷方式为可选组件；
- 覆盖安装时先备份再恢复 `Data\Save\System.sav`，编号存档不参与覆盖；
  卸载时先把整个 `Data\Save` 改名为 `.save-keep`，删除其余 `Data` 内容后
  再恢复；若改名失败则保留整个 `Data`，避免误删玩家存档；
- 安装包使用和 exe 相同的高清图标，并写入版本、公司、产品名和版权。
- 安装信息写入 HKCU 卸载注册表项，卸载器同时删除开始菜单和可选桌面快捷方式。
- 卸载器删除 `README.txt`、`按键功能指引.txt` 与 `checksums.txt`；玩家存档
  仍按上面的 `.save-keep` 流程保留。

生成安装版需要 NSIS 3.x 的 `makensis.exe`。脚本依次查找
`MAKENSIS_BIN`、`--makensis PATH`、项目内
`work/out/tools/nsis-*/nsis-*/makensis.exe` 中版本最高者（当前 3.13）
以及常见系统安装路径；低于 3.13 时给出警告；
缺失时真实打包会停止，`--no-setup` 可只生成便携包。编译时脚本把
`TEMP`/`TMP` 指向 `work/out/nsis/temp`，避免本机临时目录权限导致
`Internal compiler error #12345`。

在带有 Low Mandatory Level 的工作区（例如 Codex/DSH 沙箱）中，新生成的
`Setup.exe` 会继承 Low 完整性标签；Windows 随后会以低完整性启动它，导致
NSIS 无法写普通 `%TEMP%`，表现为
`NSIS Error: Error writing temporary file. Make sure your temp folder is valid.`
或错误码 2。打包脚本在 NSIS 完成后会自动调用
`tools/package/normalize_windows_integrity.sh`：检测到 Low 标签时，在同一个
卷上最近的非 Low 目录中复制一份，再移回原路径，使文件保持 Medium 完整性，
内容与 SHA-256 均不变。该修复不需要管理员权限。

如果手工搬运旧包时使用了保留 ACL 的复制方式，可以用同一脚本单独修复：

```bash
bash tools/package/normalize_windows_integrity.sh \
  work/out/dist/release-assets/0.1.1/ImoutoLife-0.1.1-windows-amd64-setup.exe
```

普通复制（资源管理器拖放、`Copy-Item` 等）到正常用户目录也会让目标文件
继承该目录的 Medium 标签；不要用 `robocopy /COPYALL` 或 `cp -a` 从 Low
工作区直接搬运可执行文件。

`--dry-run` 只报告模板是否存在，并打印媒体包前缀、源媒体总量、明文 staging
文件数/字节与最终 Data 文件数；它不构建、不导出、不打包、不复制数据。packer
尚未构建时 dry-run 会明确提示，并跳过实际打包。真实 release 导出仍会因模板
缺失而失败。

当前输出预期（体积会随构建变化，不在文档中写死最终 Setup 大小或哈希）：

- `Data/` 17 个文件：15 个明文清单文件 + `Save/System.sav` + `media.pak`；
- `media.pak` 当前为 733 个文件（无损 staging 96,848,117 B），容器大小另含
  头部/索引，实测约 92.2 MB；
- `Imouto Life.exe`、`bin\wolf_gdext.dll`、便携 ZIP 与 NSIS Setup 的体积
  以实际构建输出为准；
- 包内 `checksums.txt` 和各外部 `.sha256` 是最终校验依据。

发行 Data 验证：`smoke.gd` 输出 `pictures=4 sprites=4`；
`save_roundtrip.gd` 新游戏自动走到卧室并保存/重载均为 38 张图片，
`System.sav` 哈希前后不变。

其它选项：`--no-zip`、`--no-setup`、`--makensis PATH`、`--skip-build`、
`--force`、`--out-dir`、`--zip-dir`、`--manifest`、`--system-save`、`--preset`。

纯 Rust `wolf-shell` 与 `media-pack` 默认使用 `[profile.release-dist]`：fat LTO、
`codegen-units=1`、`strip="symbols"`、`panic="abort"`。测试仍使用默认 unwind
档，不受影响。

定制 2D/GLES3 导出模板文档（原 `GODOT_TEMPLATE.md`）及 Godot 打包脚本（`build-godot*.sh`、`package-godot.sh`、`package-android.sh`、`package-ios.sh`、`export_preset_template.py`）已于 Wave 1（`b8a6592`）归档至本地备份 `work/backup/godot-legacy-c98fc04/`。以下记录保留供历史 0.1.0–0.1.5 产物核验参考。

### 8.5 media.pak 的格式边界与图标格式

- `Data/media.pak` 是由 `media-pack` 从同一份 release manifest 中筛选 7 个媒体
  前缀生成的只读单文件包。包内只包含媒体条目；`BasicData`、`MapData`、`Save`
  和字体仍以明文散文件发布，Godot PCK 仍只包含脚本/场景/运行资源。
- 当前格式为 v2：每个条目记录原始大小、存储大小、CRC-32 和编码方式。能显著
  缩小的条目使用 zstd，已压缩或收益不足的条目保持直存；读取端仍兼容 v0.1.0
  的 v1 包。打包器写完后会重新打开包并对每个条目执行解压/CRC 校验。
- Android APK 内的媒体包命名为 `android_data/media.pak.blob.cfb`。`.cfb`
  后缀让 Godot 的 APK 写入器按“已压缩/不可压缩”处理为 ZIP `STORED`，因此
  Rust 侧可以通过 Godot `FileAccess` 随机 seek，而不必先解压/复制整包。
  `wolf-gdext.open_with_media_file()` 接收这个只读句柄；首次启动只释放
  `BasicData`、`MapData` 和初始 `System.sav`，不再把约 100 MB 的媒体包
  复制到 `user://data`。
- 该包使用固定密钥 XOR 混淆。**它是混淆，不是强加密，也不提供 DRM**：密钥在
  客户端中，能提高直接浏览/复制素材的门槛，但无法抵抗有意的逆向或提取。
- Mod overlay 仍可用：玩家/Mod 可以继续按原 `Data/` 目录结构放置同名散文件覆盖；
  `media.pak` 是只读后备，不应手工修改，需要更新内容时用 packer 重新生成。
- 打开 Godot 的 `encrypt_pck` 不能替代媒体包：它只覆盖 PCK 内的脚本/场景等资源，
  且官方导出模板不支持；它不能保护外部 `Data/media.pak`。
- Windows 的可执行文件/窗口图标最终使用 ICO（内部为多尺寸位图），不接受
  SVG。`work/Data/inusuku.png` 本身是 400×400 位图，转成 SVG 不会恢复细节；
  只有拿到真正的矢量源文件时，才值得从矢量逐档渲染。当前
  `tools/package/make_windows_icon.py` 会把 `icon_windows.png` 采样成
  程序/安装器 ICO 的全部九帧；inusuku 的
  `icon_titlebar_{16,20,24,32,40,48}.png` 仅用于运行时标题栏覆盖。
  两组资源不得交叉：安装器/程序图标必须是 `icon_windows` 系列。
  `GameView.gd` 再按实际 DPI 选择标题栏尺寸，避免把 256×256 图交给
  Windows 标题栏现场缩小。

### 8.6 单一无损媒体包命名

公开发布的资产名固定为 `ImoutoLife-<version>-<platform>-<arch>-<kind>.exe|zip|apk`。
每个平台只发布一个媒体包，不再生成标准/slim 双轨或额外后缀：

```text
ImoutoLife-<version>-windows-amd64-setup.exe
ImoutoLife-<version>-windows-amd64.zip
ImoutoLife-<version>-android-arm64.apk
SHA256SUMS.txt
```

标准 profile 统一由 `python tools/package/delta_media.py` 在
`work/out/delta/<version>/media-src/` 生成逻辑路径不变的媒体树。PNG/JPG 先按
严格像素零误差转为完整 VP8L；JPG 同时比较原字节与纯元数据剥离体。随后在同尺寸
桶内自动择优完整 VP8L、WOLFDLT1 Mode 1/2/3，并限制差分依赖深度不超过 3。
staging 完成后会递归还原全部 671 张图像并与源图逐像素比较，要求
`max_channel_diff == 0`。OGG/MP3/WAV 保持原字节直拷；媒体树最后由 v2
`media-pack` 逐条 zstd。`work/Data` 不会被修改。`--delta-src` 仍可复用已存在的
`media-src` 并重新执行严格 T=0 校验，输出文件名与发布契约不变。

```bash
bash tools/package-shell.sh --pack-media --nsis
bash tools/package-shell-android.sh --release --keystore ... --ks-user ... --ks-pass-file ...
```

（上述 `--ks-pass-file` 也可替换为 `IMOUTO_KEYSTORE_PASSWORD` 环境变量；已移除明文 `--ks-pass` 参数。）

### 8.7 0.1.0 最终发布与清理记录（2026-11-19）

本轮 Windows / Android 发布包已统一放到普通用户目录，避免从 `work/out`
继承 Low Mandatory Level / 受限 ACL：

```text
work/out/dist/release-assets/
  README.txt
  Windows\
    Imouto Life setup.exe
    Imouto Life setup.exe.sha256
    Imouto Life setup.zip
    Imouto Life setup.zip.sha256
    README.txt
    按键功能指引.txt
    SHA256SUMS.txt
  Android\
    ImoutoLife-0.1.0-arm64.apk
    ImoutoLife-0.1.0-arm64.apk.idsig
    ImoutoLife-0.1.0-arm64.apk.sha256
    README_ANDROID.txt
    checksums.txt
```

实际交付物与校验值：

| 产物 | 字节数 | SHA-256 |
|---|---:|---|
| `Imouto Life setup.exe` | 147,841,600 | `d3998c4a87858736f140f0ddec576d77221dbded2d59cbca42513a72119cd1a7` |
| `Imouto Life setup.zip` | 159,435,986 | `d5cd573d3965e0a1a663ecb1d8b903913fca39b16454f15194da0fe51bc924a2` |
| `ImoutoLife-0.1.0-arm64.apk` | 144,902,270 | `2c3157ebae1c7f97ef7cb907e1f650bcf50b6a947f091069c825cffd951baf7f` |

Windows 便携 ZIP 顶层固定为 `妹！生活 ～单色～ Godot/`，`Data/Save/` 只含
干净 `System.sav`。Windows `SHA256SUMS.txt`、Android `checksums.txt` 与 APK
签名校验均已通过。

Android 0.1.0 使用 release 签名，证书 DN 为
`CN=Imouto Life, OU=Release, O=Inusuku, L=Shanghai, ST=Shanghai, C=CN`，
证书 SHA-256 为
`ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`。
签名材料保存在：

```text
work/out/android/private/imouto-life-release.keystore
work/out/android/private/release-keystore.txt
```

这两个文件被 git 忽略，**不得上传、打进 APK/ZIP/安装器或公开文档**；必须离线备份，
后续覆盖升级必须继续使用同一 keystore 和 alias。口令只保存在同目录的本地说明文件
中，不写入仓库。

> **已被 0.1.3 取代**：上述 0.1.2 及更早版本的 release keystore 已丢失。
> 自 0.1.3 起改用 §8.12 记录的新证书；0.1.0–0.1.2 与新包不能互相覆盖安装。
> 旧证书指纹仅用于历史核验，不得再用它描述 0.1.3 候选包。

发布后清理了 `target/`、`work/out` 顶层一次性截图/日志/提交说明、旧
`ImoutoLife_fix_bundle_*.zip`、重复的 Android `media.pak`、`portable/`、
`re_all/`、`wolfmanual/` 等临时或可重建产物。`work/out` 现在只保留：

- `dist/godot/` 与 `dist/android/0.1.0/` 最终发布包；
- `android/private/` release 签名材料；
- `retail_saves/System.sav` 干净存档模板；
- `tools/nsis-3.11/` 安装器构建工具；
- `_archive/` 历史证据/报告（保留最终截图、审计报告与小型复现脚本；
  已删除其中所有旧 `.sav`）。

项目内所有 `SaveData*.sav` 已删除；`work/Data/Save/System.sav` 已用干净零售模板
重置，当前两者 SHA-256 均为
`aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`。
因此依赖旧玩家编号存档的视觉/夜间夹具测试不会再用损坏或漂移的本地存档；
需要这些夹具时应从干净模板新建，而不是恢复已删除的旧快照。
清理后工作区为 **0.66 GB / 2,794 个文件**（`work` 619.43 MB，
`work/out` 443.91 MB），`target/` 已不存在。

### 8.8 0.1.1 最终发布与真机验证记录（2026-11-20）

0.1.1 在 0.1.0 基础上落地媒体包 v2、slim WebP 媒体、Android APK 内直读、
`[profile.release-dist]` 与 aggressive 2D/GLES3 Godot 模板。六个正式产物
汇总到：

```text
work/out/dist/release-assets/0.1.1/
  ImoutoLife-0.1.1-windows-amd64-setup.exe
  ImoutoLife-0.1.1-windows-amd64.zip
  ImoutoLife-0.1.1-windows-amd64-setup-slim.exe
  ImoutoLife-0.1.1-windows-amd64-slim.zip
  ImoutoLife-0.1.1-android-arm64.apk
  ImoutoLife-0.1.1-android-arm64-slim.apk
  SHA256SUMS.txt
```

实际交付物与校验值：

| 产物 | 字节数 | SHA-256 |
|---|---:|---|
| `ImoutoLife-0.1.1-windows-amd64-setup.exe` | 122,256,849 | `b11550f2f59681a4f09695ea9c1a0157b52784d0d6c48121d737587577f05696` |
| `ImoutoLife-0.1.1-windows-amd64.zip` | 128,605,811 | `9a065e5d1da24d57517e80e2706b0089461bd5d18711c29bcf02c55a4b0ea24e` |
| `ImoutoLife-0.1.1-windows-amd64-setup-slim.exe` | 93,822,449 | `ecc9fbd44855972408a907af47cb8bbf2bac44e7fc150d65fc848c985fec4d0e` |
| `ImoutoLife-0.1.1-windows-amd64-slim.zip` | 100,538,746 | `0e890bf0762a1442c492308fa2f1105ad843e41e207c7bc739fcab19c3d7150c` |
| `ImoutoLife-0.1.1-android-arm64.apk` | 125,675,650 | `a4e39c4bc9b9c5088c406afbabd01e3a3c067b88be9af36417c04175a30f4a32` |
| `ImoutoLife-0.1.1-android-arm64-slim.apk` | 97,618,050 | `70259de9942a46cd11aa5c0d7b5703f42d4762f5172ba90a7cf85c58db2971e3` |

与 0.1.0 相比，标准 Windows setup / zip / Android APK 分别减少约
17.3% / 19.3% / 13.3%；slim 三件分别减少约 36.5% / 36.9% / 32.6%。
标准与 slim 共用同一 `media.pak` 读取路径；标准包内为逐条 zstd，
slim 包为 PNG→无损 WebP / JPEG→Q90 WebP 后的逐条 zstd。

构建来源：

- Windows 与 Android 均使用
  `work/out/godot-template/out/4.7.2-aggressive/{windows,android}/` 下的
  定制模板；打包脚本通过 `GODOT_TEMPLATE_WINDOWS` /
  `GODOT_TEMPLATE_ANDROID` 或 `--template` 引入，退出后恢复
  `godot/export_presets.cfg`。
- Android 使用 `--release` + 现有 release keystore 签名，证书 SHA-256 仍为
  `ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`，
  与 0.1.0 一致，因此 `adb install -r` 覆盖安装保留玩家数据。
- `dist/godot*/`、`dist/android*/0.1.1/` 下仍保留各自的 `README*`、
  `checksums.txt` / `SHA256SUMS.txt` 与 APK `.idsig` 签名旁车文件；
  `release-assets/0.1.1/SHA256SUMS.txt` 只覆盖上述六个主产物。

真机验证（OnePlus PJZ110，Android 15 / SDK 35，arm64-v8a，adb serial
`700a70e2`）：

- 标准 APK 与 slim APK 均先行 `adb install -r` 覆盖安装；未执行
  `pm clear`，`user://` 数据保留。
- 冷启动日志确认 `Godot Engine v4.7.2.stable.custom_build`、
  OpenGL ES 3.2 / Adreno 830、`wolf-gdext: open ... [build v0.1.1]`、
  `startup: ready_ms` 与首帧音效/画面命令。
- Android 资源释放日志确认媒体包不再复制：标准包稳定启动为
  `copied=0 removed=0 skipped=true`；切换标准/slim 媒体清单时最多复制
  14 个明文负载文件（约 3.5 MB），`media.pak` 始终从 APK 内
  `android_data/media.pak.blob.cfb` 随机读取。
- 标准包与 slim 包均能渲染标题画面；标准包随后自动续读 slot 1 存档并显示
  剧情文本框，进程持续存活。`dumpsys package` 确认
  `versionName=0.1.1`、`versionCode=2`。
- 启动日志无 `non-existent interface function`、
  `Failed to load class method`、panic、媒体包 CRC/读取错误或崩溃；
  logcat 中的系统级 `panic` 字样来自无关厂商进程 `oiface`。
- Windows 标准与 slim 目录均用打包后的 `Imouto Life.exe --headless
  --quit-after 180` 直接加载包内 `Data/media.pak`，`exit=0`；
  `wolf-gdext ... [build v0.1.1]`、字体、首帧音效命令均正常。

### 8.9 0.1.1 iOS 退出项修复后的八包发布（2026-11-21）

iOS 不允许应用主动终止进程；标题页第三项“退出游戏”触发 opcode 175 后，
旧前端只能停在最后一帧。游戏层新增宿主开关，iOS 在打开会话时关闭该行：
标题选项只保留 `menu1`/`menu2`，CE43 的 `Picture/menu3_b.png`（图片槽 5）
同步隐藏，鼠标/方向键也不会命中第三行。Windows 与 Android 保持原三行菜单，
`menu3` 仍会正常发出退出请求。

六个 Windows/Android 产物已用同一源码重新构建，并与两个 iOS full IPA
一起汇总到
`work/out/dist/release-assets/0.1.1/`：

| 产物 | 字节数 | SHA-256 |
|---|---:|---|
| `ImoutoLife-0.1.1-windows-amd64-setup.exe` | 122,380,899 | `d8577234e24072112d2b46cefdf5ddf42577727538ffd3e96a8ea6fe5a2ee51a` |
| `ImoutoLife-0.1.1-windows-amd64.zip` | 128,689,509 | `c2ffd32930856635bc8a3404976d0710a6ca98af6bc1308eca6365b2b6daa00e` |
| `ImoutoLife-0.1.1-windows-amd64-setup-slim.exe` | 93,908,231 | `94a75d42d91e25f4d92b0907cf75dbd429895595dc5684e340d7fb1f9f0d7015` |
| `ImoutoLife-0.1.1-windows-amd64-slim.zip` | 100,622,445 | `ecd784115d71a295b4ae8c5c6deb2787398118998776c852415d1d1dd243c398` |
| `ImoutoLife-0.1.1-android-arm64.apk` | 125,778,249 | `8e920ff1b321bd54e51b97386ab7ba22f0e8d0382fda3816213d8686eaa42a99` |
| `ImoutoLife-0.1.1-android-arm64-slim.apk` | 97,712,457 | `5d09d447dcbd004c721a61013241f39719a86db007e588002e86152304210aa5` |

验证：

- `cargo fmt --all -- --check`、`cargo check -q --workspace` 与
  `cargo check -q -p wolf-gdext --target aarch64-apple-ios` 通过；
- 新增两项回归：两项标题菜单仍识别为固定图片按钮布局；关闭退出行后
  选项/源索引为 `menu1,menu2` / `0,1`，槽 5 隐藏且第三行无命中；
- `bash tools/smoke-godot.sh` 全绿；
- 四个 Windows ZIP/APK 内的 GDExtension 二进制哈希分别与本次
  `godot/bin/wolf_gdext.dll` / `godot/bin/android/arm64-v8a/libwolf_gdext.so`
  一致；Android APK 通过 `verify-apk` 与 release 签名检查；
- Windows 标准/slim 成品均执行 `Imouto Life.exe --headless --quit-after 180`，
  加载包内 `Data/media.pak` 后 `exit=0`。

工作区整包测试仍受既有缺夹具/历史用例影响：
`m1_title_load::title_menu_load_restores_a_save_into_the_bedroom_hud` 与
`m18_t18_regressions::hidden_and_transparent_pictures_do_not_report_hover`
各失败 1 条，均不在本次标题退出过滤路径上；本轮相关测试
`m1_title_load` 5 条中除上述既有加载夹具用例外均通过。

iOS 私有链路同步用提交 `fab1413` 重建（Actions run `44794833504`，6m04s），
产物位于 `work/out/dist/ios/0.1.1/`：

| 产物 | 字节数 | SHA-256 |
|---|---:|---|
| `ImoutoLife-0.1.1-ios-arm64-unsigned-engine.ipa` | 32,405,233 | `17224984a19e29ea82822a0fe2d5ba00e55eec90e2b08b25de1ac9086fec29ff` |
| `ImoutoLife-0.1.1-ios-arm64-unsigned.ipa` | 153,404,823 | `c742d0f4dfff48eda40ed749859e1b67bb66eeb32685e14706a89cf483e12ff6` |
| `ImoutoLife-0.1.1-ios-arm64-unsigned-slim.ipa` | 125,346,535 | `f44487f7af9ad4f127e9397570e3e8443c0238c7d0298dbae0d6e354a995759e` |

标准 full 注入 `dist/godot/0.1.1/Data`（`media.pak` SHA-256
`69cedce1b07e024f1856bbecd6a6a324eab316a3fd5646ffa8128152bc7e329c`），
slim full 注入 `dist/godot-slim/0.1.1/Data`（`media.pak` SHA-256
`36e7ab21c9b3826bf1807fb8cdebb6d3989c2b9e765bcf821e65ec4111b7edc9`）。
两者均带 `NotoSansCJKsc-Bold.otf`，`Info.plist` 的显示名为
“妹！生活 ～单色～”、Bundle ID 为 `com.inusuku.imoutolife`，Data/BasicData
与 ZIP CRC 校验通过。两个 full IPA 已上传 GitHub Release `v0.1.1`；
engine-only IPA 保留在 CI artifact/本地。

GitHub Release `v0.1.1` 的六个 Windows/Android 资产、两个 iOS full IPA 与
`SHA256SUMS.txt` 已同步为本轮文件；聚合校验覆盖八个包，GitHub API 返回的
`sha256:` 摘要与本地表逐项一致。

### 8.10 0.1.2 三端构建与暂缓上传（2026-11-23）

0.1.2 使用提交 `3ff1fe9` 构建，版本号为 Rust workspace / Windows 文件版本
`0.1.2`、Android `versionName=0.1.2` / `versionCode=3`、iOS 短版本
`0.1.2` / 构建号 `3`。Windows 与 Android 继续使用
`work/out/godot-template/out/4.7.2-aggressive/` 下的定制模板。

产物位置：

```text
work/out/dist/
  godot/
    ImoutoLife-0.1.2-windows-amd64-setup.exe
    ImoutoLife-0.1.2-windows-amd64.zip
    ImoutoLife-0.1.2-windows-amd64-setup-slim.exe
    ImoutoLife-0.1.2-windows-amd64-slim.zip
  android/0.1.2/ImoutoLife-0.1.2-android-arm64.apk
  android-slim/0.1.2/ImoutoLife-0.1.2-android-arm64-slim.apk
  ios/0.1.2/ImoutoLife-0.1.2-ios-arm64-unsigned-engine.ipa
  ios/0.1.2/ImoutoLife-0.1.2-ios-arm64-unsigned.ipa
  ios/0.1.2/ImoutoLife-0.1.2-ios-arm64-unsigned-slim.ipa
  SHA256SUMS.txt
```

| 产物 | 字节数 | SHA-256 |
|---|---:|---|
| `ImoutoLife-0.1.2-windows-amd64-setup.exe` | 122,384,945 | `2ebbf6e37333e7559bf3fba4f23f1b22374e893f9941b2a9d397f64b0369549e` |
| `ImoutoLife-0.1.2-windows-amd64.zip` | 128,697,052 | `c0cd65b8bdb5cb89b466ab531768e26baf947da73fe0e54612c768954c48d6b9` |
| `ImoutoLife-0.1.2-windows-amd64-setup-slim.exe` | 93,920,768 | `17bee6e79a20fb0e508fb678ddb1ab934433159915ea20ad9f09395dbcf4dd7c` |
| `ImoutoLife-0.1.2-windows-amd64-slim.zip` | 100,629,988 | `adf634bc35032100e72c0a1111d74b3a983567581027fceda12b101c1bb35440` |
| `ImoutoLife-0.1.2-android-arm64.apk` | 127,736,137 | `bb41fb975de78f9c7510721995619f320685c129fe0c6aee142dc7ec5bbe7576` |
| `ImoutoLife-0.1.2-android-arm64-slim.apk` | 99,670,345 | `e4b6819111d6740de37e75579a4dc7e32a46466a64cd8520a00fd0fe7d60c951` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned-engine.ipa` | 32,423,667 | `63ab2e9d9bae9510382af0e125a07d5d91b013df534437c992df17966b78db61` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned.ipa` | 153,423,257 | `49301e25d163934226c32c4cf6c153a05d839399b4c275b80b1f2465f0aad2cc` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned-slim.ipa` | 125,364,969 | `7a0cf503c2d2510b7e4bbdc130d5bcf0d346b36c45df6b38b35f3b0115d98ff4` |

iOS engine-only IPA 由 GitHub Actions `iOS Unsigned IPA` run `45043781849`
（提交 `3ff1fe9`）产出；Windows 侧随后注入标准/slim Data 与
`NotoSansCJKsc-Bold.otf`。三个 IPA 的 `Info.plist` 均为
`CFBundleShortVersionString=0.1.2`、`CFBundleVersion=3`、Bundle ID
`com.inusuku.imoutolife`、最低系统版本 `15.0`；两个 full IPA 的
`Payload/ImoutoLife.app/Data/BasicData`、`Data/Save/System.sav`、媒体包和
字体均存在。

验证结果：

- `work/out/dist/SHA256SUMS.txt` 的九个包全部通过 `sha256sum -c`；
- 标准/slim Windows 成品分别执行
  `Imouto Life.exe --headless --quit-after 180`，均 `exit=0`，
  `wolf-gdext ... [build v0.1.2]`，加载包内 `Data/media.pak` 成功；
- 两个 Android APK 均通过 `android_data.py verify-apk --require-so`，
  包含 arm64 `libwolf_gdext.so`、36 个 assets 与 15 个 manifest 文件；
  release 签名 v2/v3 通过，证书 SHA-256 仍为
  `ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`；
- 标准媒体包 SHA-256 为
  `69cedce1b07e024f1856bbecd6a6a324eab316a3fd5646ffa8128152bc7e329c`，
  slim 媒体包为
  `36e7ab21c9b3826bf1807fb8cdebb6d3989c2b9e765bcf821e65ec4111b7edc9`；
  Windows、Android、iOS 三端同名变体一致；
- Windows ZIP 与 Android manifest 均只带干净 `Data/Save/System.sav`
  （155,615 B，SHA-256 `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`），
  不含本地 `SaveDataNN.sav`。

按用户要求，本轮在 Android/iOS 包完成后停止：**没有创建 `v0.1.2` tag，
没有创建或上传 GitHub Release，也没有上传任何平台包**。旧 `0.1.0` /
`0.1.1` 包体、`release-assets/0.1.1/` 重复副本、`portable/`、`slim/`、
`ios-actions/`、NSIS 临时区和 Android 媒体暂存已清理；定制模板、
release keystore、iOS 字体、`work/Data`、`retail_saves/` 与 0.1.2 成品保留。

> **后续源码修复警告（2026-11-23）**：`regression_audit_and_progress_bar_fix_adac9c3.md`
> 的格子进度条复发问题随后已在源码修复；上述由 `3ff1fe9` 构建的成品已由
> §8.11 的 `715dbd5` 重打产物取代。正式上传前只需使用 §8.11 的九个包。

### 8.11 0.1.2 修复后重打与清理（2026-11-23）

从提交 `715dbd5`（含浴室被发现时 `510..=511` 计时条即时清理）重打
Windows/Android/iOS 全部 0.1.2 包。Windows 与 Android 继续使用
`work/out/godot-template/out/4.7.2-aggressive/` 定制模板和原 release
keystore；iOS engine-only IPA 由 GitHub Actions
`iOS Unsigned IPA` run `45130178429` 产出，再在 Windows 侧注入标准/slim
Data 与 `NotoSansCJKsc-Bold.otf`。

| 产物 | 字节数 | SHA-256 |
|---|---:|---|
| `ImoutoLife-0.1.2-windows-amd64-setup.exe` | 122,370,789 | `1fffdce5bb16fe4e305a77dc3cc986df1f8fbd8083d3256098a5b41769f94e2a` |
| `ImoutoLife-0.1.2-windows-amd64.zip` | 128,698,478 | `9bccabfd23286c6c57268f577af1023ca3086329e0ddd8c38a919885bd313cf9` |
| `ImoutoLife-0.1.2-windows-amd64-setup-slim.exe` | 93,911,288 | `32d7a0bc94e062d0a32ffd4f4ee0490c3eae3935db5d1e3247985540194c5021` |
| `ImoutoLife-0.1.2-windows-amd64-slim.zip` | 100,631,415 | `4ffb17c1df4b880166f1b21f7de12c79512ad70a70cdb755b2a6882fbaab0fb0` |
| `ImoutoLife-0.1.2-android-arm64.apk` | 127,740,233 | `ec42747792c63850ac410f0ed6d69602a87854ecb353b2b0d46e93591d2f2a23` |
| `ImoutoLife-0.1.2-android-arm64-slim.apk` | 99,674,441 | `b6dc4d1a38e67cf75ecb271651a95e5aaa1896638ffcfbe94a628b1afa6cebc6` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned-engine.ipa` | 32,425,481 | `06408ae72b4369140693c5291236c87a9b6235990556a2c405b5b3a0944ad77f` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned.ipa` | 153,425,071 | `b7a9e073a608e5d54185a4c04cc0773a030851f812054cd7da50a2a17aa3fdfe` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned-slim.ipa` | 125,366,783 | `f2d3224ec7f4b8d950881b3227a3e165ac3a44726aeb7afa82dbdece039114ce` |

验证结果：

- `work/out/dist/SHA256SUMS.txt` 九个包全部通过 `sha256sum -c`；
- Windows 标准/slim 均 `--headless --quit-after 180` 返回 0，
  日志显示 `wolf-gdext ... [build v0.1.2]`，包内 DLL 与
  `godot/bin/wolf_gdext.dll` SHA-256 完全一致
  （`7dc7c0280bc625e5975abc5510b5930a906534228736e8745e8843fdbb5280ef`）；
- 两个 APK 均通过 `android_data.py verify-apk --require-so`，v2/v3
  release 签名通过，证书 SHA-256 仍为
  `ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`；
  APK 内 `libwolf_gdext.so` 与构建产物一致
  （`d01ab90da7dbaacd64789d36a7558aa5aa6ecdbef5143d045b5943263f2a1c90`）；
- 三个 IPA 均为 0.1.2/build 3；full/slim 含 `Data/BasicData`、
  干净 `Data/Save/System.sav`、`NotoSansCJKsc-Bold.otf` 与 `media.pak`；
- 标准 `media.pak` 在 Windows/Android/iOS 三端均为
  `69cedce1b07e024f1856bbecd6a6a324eab316a3fd5646ffa8128152bc7e329c`，
  slim 均为 `36e7ab21c9b3826bf1807fb8cdebb6d3989c2b9e765bcf821e65ec4111b7edc9`；
- Windows ZIP 与两个 IPA 的 `Data/Save` 均只含 `System.sav`
  （155,615 B，SHA-256 `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`）。

已创建 GitHub pre-release `v0.1.2`
（`https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases/tag/v0.1.2`，
release id `455119795`），上传九个包与根 `SHA256SUMS.txt`。GitHub API
返回的十个资产大小与 SHA-256 摘要均与本地一致；release 标记
`prerelease=true`、`draft=false`，`v0.1.0` 仍是 latest 正式版。

清理只移除可重建构建缓存和一次性临时产物；`work/out/godot-template/`、
release keystore、iOS 字体、`work/out/retail_saves/System.sav`、`work/Data`
与最终 0.1.2 包均保留。

### 8.12 0.1.3 Android 新签名本地候选（2026-11-30，未发布）

> **已被 §8.15 取代**：本节记录 `versionCode=4` 的旧候选，构建于全仓审计
> 整改之前。最终验收请使用 §8.15 中从当前 master 重打、`versionCode=5`
> 的 APK；旧文件不再作为交付候选。

用户确认 0.1.3 改用新 release 证书，不再要求与 0.1.2 同签名。本轮仅构建
Android arm64-v8a 本地候选；Windows/iOS 最新可用发行包仍为 0.1.2。该候选
尚未经用户实机验收，不得上传或发布。

构建输入：

- Rust/GDScript 当前工作树、Godot 4.7.2 aggressive Android 模板
  `work/out/godot-template/out/4.7.2-aggressive/android/android_release.apk`
  （21,775,866 B；引擎 56,326,880 B / SHA-256
  `12f6a51ec8bf6f99184531d9bee7f5306d20204b526bfab41cb62d741803fe9d`）。
- manifest 剪枝后的 `standard-delta` 媒体树
  `work/out/delta/0.1.3/media-src`：733 个文件、342 个 patch；打包
  `media.pak` 82,949,312 B / SHA-256
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`。
- 干净 `System.sav`：155,615 B / SHA-256
  `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`。

本地候选输出目录 `work/out/dist/android/0.1.3/`：

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `ImoutoLife-0.1.3-android-arm64.apk` | 107,972,937 | `35dbd2b9e1d927de7eb737bf9e62828e82a82c24db515a66f0260138a7d8ea75` |
| `README_ANDROID.txt` | 2,166 | `5ad47fd3718bb592c49c926c88b169539b536c91113e9556de7599db19680d8e` |
| `SHA256SUMS.txt` | 101 | `06065e6ad7fc1c2365dcce874d30ad4167c75dffa018e211199422fc8c393114` |
| `checksums.txt` | 333 | `f4e98df6e268a4b5b31bee7deac95c605741d7272a71ea0ee53acf278d32a3af` |
| `ImoutoLife-0.1.3-android-arm64.apk.idsig` | 858,686 | `baecd8a000074a1cf4a86e84d6b416d5b9ac19f4c6c1e101898e7d866a6401f5` |

新 release 签名材料：

```text
work/out/android/private/imouto-life-release-2026.keystore
work/out/android/private/release-keystore.txt
work/out/android/private/imouto-life-release-2026-backup.zip
```

- alias：`imoutolife`；PKCS#12；RSA 4096；有效期 10000 天。
- 证书 DN：`CN=Imouto Life, OU=Release, O=Inusuku, L=Shanghai, ST=Shanghai, C=CN`。
- 证书 SHA-256：
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`。
- 旧证书 SHA-256
  `ea94042afd8ced39ddbd03137bfaeee4fdb74ae31220a1698fb368544a4dd653`
  仅用于历史记录；0.1.3 不包含旧私钥，也无法生成与 0.1.2 相同的签名。
- 口令只保存在本地说明文件；签名材料被 git 忽略，不得上传。新备份 ZIP 必须
  立即复制到离线介质；一旦丢失，后续版本无法覆盖升级。

验证结果：

- `aapt dump badging`：`com.inusuku.imoutolife`、`versionCode=4`、
  `versionName=0.1.3`、`minSdk=24`、`targetSdk=36`、`arm64-v8a`。
- `apksigner verify --print-certs`：v2/v3 均通过；证书 SHA-256 与 keystore
  一致，RSA 4096；v1 未启用。
- `zipalign -c -P 16 -v 4` 通过；`android_data.py verify-apk --require-so`
  通过（124 个 ZIP 条目、36 个 assets、15 个 manifest 文件、arm64 SO 存在）。
- APK 内 `assets/android_data/media.pak.blob.cfb` 的 SHA-256 为
  `8761e605…7e57`，与 staging 的 `media.pak` 一致；`libwolf_gdext.so` 为
  2,263,776 B / SHA-256
  `8cfc1185027728d571aede260e57426aa4d2442b1bdd549df764d1a89a86e3ac`，
  与 `godot/bin/android/arm64-v8a/` 构建产物一致。
- `cargo fmt --all -- --check`、整仓 Clippy、无数据 workspace 测试、
  `wolf-cli verify`（PASS 64 / 1 pending）与完整 Godot headless
  smoke 均通过。

升级要求：0.1.2 及更早版本与 0.1.3 的签名不同，Android 会拒绝直接覆盖
安装。若该候选验收通过并发布，升级前先在旧版中导出/备份存档，再卸载旧版并
安装新版；卸载会删除应用私有目录中的存档。首次安装后，后续正式版必须继续
使用本证书。

本轮清理移除了 `target/debug/incremental`、`target/release`、
`target/test-scratch`、旧测试 APK、`_probe/`、`android-test-custom-template/`、
`release-cache/`、`media-delta-feasibility/`、`verify-apk-media.pak` 等
可重建或一次性产物。清理后仓库 14G，`work` 3.5G（`work/Data` 182M、
`work/out` 3.3G，其中 dist 117M、定制模板 3.0G），`target` 11G。

公开状态与误发布事故：

- 该候选未经用户验收即被误创建 tag `v0.1.3` 与 GitHub Release
  `463134201`；用户指出后，Release 与远端/本地 tag 均已删除。撤下前三个
  资产各有 1 次下载（APK、`README_ANDROID.txt`、`SHA256SUMS.txt`，共 3
  次），该影响无法回收。
- 当前仓库不存在 `v0.1.3` tag/Release，GitHub latest 仍为 `v0.1.2`。
  未取得用户明确验收与发布授权前，不得重新创建 tag/Release 或上传资产。
- 本候选构建于全仓审计整改 `65ff945` 之前，不包含这些修复（含外部存档
  导入 P0 防护），且尚未重打。若验收后需要发布，应从当前 master 重新
  构建并递增 `versionCode`，不得复用或替换本次误发布的构建。

### 8.13 0.1.3 Windows standard-delta 本地候选（2026-11-30，未发布）

Windows 首次构建误用了官方模板与未剪枝标准媒体，已整包作废。随后从当前
`master` 工作树重打，使用：

- Godot 4.7.2 aggressive Windows 定制模板
  `work/out/godot-template/out/4.7.2-aggressive/windows/godot_windows_template_release_x86_64.exe`
  52,120,576 B / SHA-256
  `1aaad3f70f4e65b1017ef8ed9d1801209c6a09168a53dcae9761cd097793731e`；
- `tools/package-godot.sh --delta --delta-src work/out/delta/0.1.3/media-src`；
- manifest 剪枝后的 733 个媒体文件（342 个 `WOLFDLT1` mode-1 patch：
  146 JPEG + 196 PNG），再经现有 `media-pack --compression auto
  --zstd-level 9` 逐条打包；
- 干净 `System.sav`：155,615 B / SHA-256
  `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`。

构建命令：

```bash
GODOT_BIN="/e/Study/tools/Godot_v4.7.2-stable/Godot_v4.7.2-stable_win64.exe" \
GODOT_TEMPLATE_WINDOWS="$PWD/work/out/godot-template/out/4.7.2-aggressive/windows/godot_windows_template_release_x86_64.exe" \
bash tools/package-godot.sh --delta \
  --delta-src work/out/delta/0.1.3/media-src --force
```

产物：

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `0.1.3/Imouto Life.exe` | 52,488,256 | `3f3ad2b8cb1d4bcbd90733903419157f29062279aa645068dbc2eca679c391b4` |
| `0.1.3/bin/wolf_gdext.dll` | 2,444,288 | `94bbcc24ceff4b8ee1ea701532c5ca5aa21cf281512b5dcbe483f1cb7949fb30` |
| `0.1.3/Data/media.pak` | 82,949,312 | `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57` |
| `ImoutoLife-0.1.3-windows-amd64.zip` | 110,878,358 | `7fd1f82ef4d8ad52c278d0de779158141879381af5196f8e19787ca47ef00bbb` |
| `ImoutoLife-0.1.3-windows-amd64-setup.exe` | 104,311,338 | `9ad1cf25dd01839a568ad59224ad2e94ebc292f8790e9c86030be731c1df0467` |

标准媒体基线为 100,773,072 B / SHA-256
`69cedce1b07e024f1856bbecd6a6a324eab316a3fd5646ffa8128152bc7e329c`；
delta 包减少 17,823,760 B（17.687%）。两个包均使用同一 `media-pack` 与
`--zstd-level 9`；delta 包显式重打后逐字节一致。

无损边界：

- 容器、音频、329 张 full 图和 62 个非图像文件逐字节无损；
- 196 个 PNG patch 解码后 RGBA 逐字节一致；
- 146 个 JPEG patch 因 Pillow 打包解码与 Rust `image` 运行时 IDCT 舍入不同，
  共 145,077 个像素位置有差异，最大通道差 2；patch 本身为无损 WebP `VP8L`，
  没有启用 Q90 或稀疏裁剪。

验证：

- `Data/media.pak` 大小与 SHA-256 精确匹配 Android 0.1.3 候选；
- 包内 `checksums.txt`、外层 `SHA256SUMS.txt`、ZIP CRC 与便携包顶层目录
  `妹！生活 ～单色～ Godot/` 全部通过；
- `Imouto Life.exe --headless --quit-after 180` 返回 0，日志为
  `Godot Engine v4.7.2.stable.custom_build`、
  `runtime v4.7.2.stable.custom_build`、`[build v0.1.3]`；
- 打包后 `godot/export_presets.cfg` 已恢复，`custom_template/release` 仍为空。

该包仅作为本地验收候选，未创建 tag、未上传 Release，也未改动 GitHub 上的
0.1.2 发行包。

### 8.14 iOS 定制模板接入（2026-11-30）

iOS 自定义模板必须是 ZIP，而不是裸 `.a` 或目录。Godot 4.7.2 的
`generate_bundle=yes` 会生成完整 Xcode 工程 bundle；若直接使用该 bundle，
CI 环境缺少 MoltenVK 时可能因 Xcode 工程无条件引用
`MoltenVK.xcframework` 而失败。因此采用更稳妥的组装方式：

1. `tools/build-godot-template.sh --aggressive --ios` 在 macOS 上以
   `platform=ios target=template_release arch=arm64 generate_bundle=yes`
   构建 aggressive 引擎；
2. 以官方 `4.7.2.stable/ios.zip` 为骨架，保留 Xcode 工程、模拟器/debug
   切片和 `MoltenVK.xcframework`；
3. 仅替换 `libgodot.ios.release.xcframework/ios-arm64/libgodot.a` 为自建
   release 设备库，重新生成 `work/out/godot-template/out/4.7.2-aggressive/ios/ios.zip`；
4. `tools/package-ios.sh --template <ios.zip>` 临时写入 iOS preset 的
   `custom_template/release`，导出后比对
   `ImoutoLife.xcframework/ios-arm64/libgodot.a` 哈希并自动恢复 preset。

`.github/workflows/ios-unsigned.yml` 已改为：

- 先下载官方模板仅作为骨架；
- 在 `macos-latest` 上编译 aggressive iOS 模板；
- 删除官方 `ios.zip` 与 Godot 源码树后再打包，防止静默回退官方模板；
- 上传 `ImoutoLife-<version>-ios-custom-template` 与 unsigned IPA 两个
  Actions artifact；不创建 tag/Release。

首次 macOS CI 验证（2026-11-30，工作流 run #7 / run id `46400460043`，
提交 `73eef66`）全部步骤成功：模板构建 10:30:10Z–10:36:53Z，GDExtension
10:36:53Z–10:39:33Z，Godot 导出与无签名 `xcodebuild` 10:39:33Z–10:43:53Z。
两个 artifact 均上传成功：

- `ImoutoLife-0.1.3-ios-custom-template`，231 MB，GitHub artifact digest
  `sha256:1c874969785a2c336657115065539f033c2d96f784bf9d79854da54d0e7356b1`；
- `ImoutoLife-0.1.3-ios-arm64-unsigned`，25.2 MB，GitHub artifact digest
  `sha256:f1eb1ed5da69780505b6e435398190ea019d69602a6f09779c27f26b19bfc78d`。

本地下载的模板 artifact 为 241,946,784 B / SHA-256
`1c874969785a2c336657115065539f033c2d96f784bf9d79854da54d0e7356b1`；
解包得到 `ios.zip` 245,850,709 B / SHA-256
`961cf177306502662c1d6c8d33fabcb9ae6bc3445369b4b1440fa78ace5a2a04`，
共 76 个条目。设备 release 库
`libgodot.ios.release.xcframework/ios-arm64/libgodot.a` 为 222,133,360 B /
`fbee5ada187ac05e830a87943e3a7d9c071799e31495ea501374c3f8462c2376`；
`MoltenVK.xcframework/ios-arm64/libMoltenVK.a` 6,917,632 B。`ios.zip` 的
ZIP CRC 与产物内 `.sha256` 均通过，已放入
`work/out/godot-template/out/4.7.2-aggressive/ios/` 供 TUI 与发布脚本复用。

上述 digest 是 GitHub artifact ZIP 的摘要，不是模板 ZIP 或 IPA 文件本身的
SHA-256。该 run 证明模板构建、GDExtension、Godot 导出、无签名 `xcodebuild`
与 artifact 上传链路已贯通；尚未完成真机/模拟器启动和 180 帧验收，不能
据此声称 iOS 定制模板已通过实机验证。

### 8.15 0.1.3 三端最终本地候选（2026-11-30，未发布）

> **已被 §8.16 取代（三端）**：本节是 Rust 1.99.1、
> Python 3.10.11、NSIS 3.11 工具链下的候选；最终验收请使用 §8.16
> 用 Rust 1.100.1 / Python 3.15.2 / NSIS 3.13 重打的 Windows 与
> Android 包，以及重新构建的 iOS build 5 包。

本轮从当前 master（`27eadda` 加本轮打包脚本/预设改动）重打三端候选，
取代 §8.12 的 `versionCode=4` Android 旧包。Windows、Android 与 iOS
均使用定制 Godot 4.7.2 aggressive 导出模板：

| 平台 | 模板 | 字节数 | SHA-256 |
|---|---|---:|---|
| Windows | `godot_windows_template_release_x86_64.exe` | 52,120,576 | `1aaad3f70f4e65b1017ef8ed9d1801209c6a09168a53dcae9761cd097793731e` |
| Android | `android_release.apk` | 21,775,866 | `82120c5bb24031510476b873b76fb105f96c6f6cb6e2a5bd884831cde322566d` |
| iOS | `ios.zip` | 245,850,709 | `961cf177306502662c1d6c8d33fabcb9ae6bc3445369b4b1440fa78ace5a2a04` |

Android 模板内引擎为 `12f6a51ec8bf6f99184531d9bee7f5306d20204b526bfab41cb62d741803fe9d`；
iOS 模板内设备 release 引擎库为
`fbee5ada187ac05e830a87943e3a7d9c071799e31495ea501374c3f8462c2376`。

三端使用同一份 manifest 剪枝后的 `standard-delta` 媒体源：733 个文件、
342 个 `WOLFDLT1` mode-1 patch（146 JPEG + 196 PNG），再经现有
`media-pack --compression auto --zstd-level 9` 打包。最终
`Data/media.pak` 均为 82,949,312 B / SHA-256
`8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`，
比 100,773,072 B 基线减少 17,823,760 B（17.687%）。

产物：

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `work/out/dist/godot/0.1.3/Imouto Life.exe` | 52,488,256 | `3f3ad2b8cb1d4bcbd90733903419157f29062279aa645068dbc2eca679c391b4` |
| `work/out/dist/godot/0.1.3/bin/wolf_gdext.dll` | 2,444,288 | `94bbcc24ceff4b8ee1ea701532c5ca5aa21cf281512b5dcbe483f1cb7949fb30` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64.zip` | 110,878,358 | `7fd1f82ef4d8ad52c278d0de779158141879381af5196f8e19787ca47ef00bbb` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64-setup.exe` | 104,311,338 | `9ad1cf25dd01839a568ad59224ad2e94ebc292f8790e9c86030be731c1df0467` |
| `work/out/dist/android/0.1.3/ImoutoLife-0.1.3-android-arm64.apk` | 107,977,033 | `a2cda522180d5aa4ff65b048d238c865f9267f755b6be0aff68250798a4ce8c0` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa` | 26,559,962 | `a680fffe32d54f1b6bf14e5cfce20e14226038cc5527d713c53c74cb5d086117` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 129,735,792 | `03d3e3a954599bf9ef188b4518b6d681fba067ab08f75c0d5a0daf6b587c58d7` |

验证结果：

- Windows 成品 `--headless --quit-after 180` 返回 0，日志为
  `Godot Engine v4.7.2.stable.custom_build`、
  `runtime v4.7.2.stable.custom_build`、`[build v0.1.3]`；外层/内层
  SHA-256 与 ZIP CRC 通过。
- Android APK 为 `versionCode=5` / `versionName=0.1.3` / arm64-v8a；
  `libgodot_android.so` 与模板哈希一致，`libwolf_gdext.so` 为
  2,267,664 B /
  `5f99e0df49072b1879434276aead62659556f9339c28f1f6612cd048012139a8`，
  与当前 master 的
  `godot/bin/android/arm64-v8a/` 产物一致；`media.pak` 哈希一致；
  新证书 SHA-256 为 `568b54bb...`，v2/v3 签名、zipalign 与
  `verify-apk --require-so` 均通过。
- iOS full IPA 的 `Info.plist` 为 0.1.3 / build 4，Bundle ID
  `com.inusuku.imoutolife`，最低 iOS 15.0；`Data/BasicData` 9 个文件、
  `Data/Save` 仅 `System.sav`、Noto 字体与 `media.pak` 哈希均正确，
  ZIP CRC 通过，主可执行文件保留 `100755` 权限。
- iOS engine-only IPA 由 macOS CI 定制模板导出；`package-ios.sh` 在 CI
  内已比对导出后的 `ImoutoLife.xcframework/ios-arm64/libgodot.a` 与模板
  库哈希。Windows/Android/iOS 均未做对应的真机启动验收。
- `tools/package_tui.py` 的 Android dry-run 已能在无临时环境变量时自动
  找到 JDK 21 与 NDK r30；`ios-inject` 默认选择已含 `media.pak` 的
  打包 Data；`--profile verify` 对现有 22 个产物检查
  `failed=0`。`bash -n tools/*.sh`、`python -m compileall -q tools`
  与 `git diff --check` 通过。

发布状态：未创建或推送 `v0.1.3` tag，未创建/编辑 GitHub Release，未上传
任何发布资产；GitHub latest 仍为 `v0.1.2`。旧 `versionCode=4` APK 不再
作为交付候选。

### 8.16 0.1.3 打包工具链整改与重打（2026-11-30，未发布）

本节记录 `package_tui.bat` / `package_tui.py` 的流程、环境与工具链审计
整改结果，以及用新工具链重打的 Windows/Android/iOS 本地候选。

**工具链**

| 组件 | 整改前 | 整改后 | 备注 |
|---|---|---|---|
| Python | PATH 默认 3.10.11 | 3.15.2 | `package_tui.bat` 优先 `PYTHON_BIN`，否则 `py -3` |
| Pillow | 3.10 下 12.3.0、3.14 下 12.2.0 | 13.0.0 | 标准差分与无损媒体都需要，不再只写“WebP 工具” |
| Rust | 1.99.1 | 1.100.1 | `rust-toolchain.toml` 仍指向 stable；本机 stable = 1.100.1 |
| rustup | 1.29.2 | 1.29.3 | 补装 `aarch64-linux-android` target |
| NSIS | 3.11 | 3.13 | 项目内 `work/out/tools/nsis-3.13/nsis-3.13/makensis.exe`，`-VERSION` 输出 `v3.13` |
| Godot | 4.7.2 | 4.7.2 | 当前稳定版，三端 aggressive 模板匹配 |
| JDK | 21 | 21.0.12.1 LTS | `package_tui.py` 自动探测 |
| Android NDK | 目录名易误读 | r30 | 目录 `29.0.14206865` 的 `source.properties` 为 `Pkg.Revision=30.0.16248370`；预检改为打印该字段 |
| SDK build-tools | 36.0.0 / 36.1.0 | 36.0.0 | Godot 本次实际选择 36.0.0 |

**脚本整改**

- `tools/package_tui.bat` 先读 `PYTHON_BIN`，其次 `py -3`，最后才回退
  `python`；版本检查与 `--no-pause` 行为保留。
- `run_command()` 把同一个解释器的 POSIX 路径写入 `PYTHON_BIN` /
  `PYTHON`，`package-godot.sh`、`package-android.sh` 的所有 Python
  调用统一改为 `"$PYTHON_BIN"`，不再依赖 PATH 中恰好是旧 Python。
- TUI 环境行新增 Python 与 Pillow 版本；Godot/Android 预检在 Pillow
  缺失时直接失败并给出安装命令。
- Android TUI 默认 debug 产物隔离到 `work/out/dist/android-debug/<version>`，
  并显式传 `--debug --out-dir`；
  `dist/android/<version>` 只保留正式 release APK，避免 debug 包覆盖
  release 包。
- `find_makensis()` 自动选择 `work/out/tools/nsis-*/nsis-*/makensis.exe`
  中版本最高者，并打印 `makensis -VERSION`；低于 3.13 时警告。
- `godot/export_presets.cfg` 的 Android `version/code` 从 5 升到 6，
  `version/name` 保持 `0.1.3`；iOS `application/version` 从 4 升到 5。
- `GameView.gd` 对 `WolfGame` 的静态类型改为运行时
  `ClassDB.instantiate("WolfGame")`，调用返回值使用显式内建类型。
  iOS 静态 GDExtension 在 macOS 编辑器导出阶段不可加载，原写法会让
  `GameView.gd` 编译失败；新 CI 日志已无 `SCRIPT ERROR` / parse error。

**重打产物**

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `work/out/dist/godot/0.1.3/Imouto Life.exe` | 52,488,256 | `3f3ad2b8cb1d4bcbd90733903419157f29062279aa645068dbc2eca679c391b4` |
| `work/out/dist/godot/0.1.3/bin/wolf_gdext.dll` | 2,446,848 | `718987cb571a804353e53d938a4e4d5db6ddd5a82cf96b3050c1313db41c4b5d` |
| `work/out/dist/godot/0.1.3/Data/media.pak` | 82,949,312 | `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64.zip` | 111,511,918 | `6d5f353a230ae8877a0979c849adde0288750d60a649f53721ccbe3418d706c2` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64-setup.exe` | 104,317,100 | `54c13a2b9c6f828a4a89039b3c152cc0e48be30438d345648560f72c984053f6` |
| `work/out/dist/android/0.1.3/ImoutoLife-0.1.3-android-arm64.apk` | 107,981,129 | `a8080f3940aec12000b4ac154cbe9aaabb23404bbc7586adb3d162506dd14e05` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa` | 26,559,925 | `3a6962068089b0457ab583aa649e00bd2297da4d2c23ec66050726a03085c27e` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 130,474,407 | `24701eaffc4aaa604e19e85d37547ec409805fd9e2ae596b0991b31dd7955df4` |

Android 包内：

- `versionCode=6` / `versionName=0.1.3` / arm64-v8a / minSdk 24 /
  targetSdk 36；
- `libwolf_gdext.so` 2,270,872 B /
  `068d317d1def10970db0997a2e2d797418bf9114d9f8fef1bd680a769947ae10`，
  与本轮 `godot/bin/android/arm64-v8a/` 产物一致；
- `libgodot_android.so` 与 Android aggressive 模板引擎
  `12f6a51ec8bf6f99184531d9bee7f5306d20204b526bfab41cb62d741803fe9d`
  一致；
- `assets/android_data/media.pak.blob.cfb` 82,949,312 B /
  `8761e605...`，与 Windows `Data/media.pak` 相同；
- release 证书 SHA-256 `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`，
  APK Signature Scheme v2/v3 通过，`zipalign -c -v 4` 通过，
  `verify-apk --require-so` 通过。

iOS 包内：

- GitHub Actions `iOS Unsigned IPA` run `46439058346`（提交 `61049a5`）
  在 macOS 上重建 aggressive 定制模板与 GDExtension，新 `ios.zip`
  SHA-256 `2e1d91f6dc50820a5ab5c71de3f644d592fe1cebcfb84446a791d59b52b9ba3d`；
- `Info.plist` 为 `0.1.3` / build `5`，Bundle ID
  `com.inusuku.imoutolife`，最低 iOS 15.0；
- `Data/media.pak` 82,949,312 B /
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`，
  与 Windows/Android 相同；
- Noto 字体 17,002,248 B / `b5f0d1a1...`，`Data/Save` 仅
  `System.sav`，主可执行文件保留 `100755` 权限，ZIP 38 个 entry 无重复、
  CRC 通过；
- 两个 IPA 的 `sha256sum -c` 通过，TUI `--profile verify` 为
  `failed=0`。

**验证**

- `package_tui.bat --list` 显示 Python 3.15.2 / Pillow 13.0.0；
  `godot --dry-run` 显示 NSIS 3.13；`android --dry-run` 显示 JDK 21、
  NDK r30 与隔离后的 `android-debug` 输出路径。
- Windows 成品 `--headless --quit-after 180` 返回 0，
  `runtime v4.7.2.stable.custom_build`、`[build v0.1.3]`；ZIP 28 个
  entry（22 个文件）CRC 通过；`sha256sum -c` 通过。
- Android `aapt2 dump badging`、`apksigner verify --verbose --print-certs`、
  `zipalign -c -v 4`、`verify-apk --require-so` 均通过。
- iOS CI 日志中无 `GameView.gd` 解析错误；修复前 run `46434080076`
  曾在静态类型 `WolfGame` 上失败。新包仍为未签名 IPA，
  尚未做真机或模拟器启动验收。
- `cargo fmt --all -- --check`、`bash -n tools/*.sh`、
  `py -3.15 -m compileall -q tools` 通过；`bash tools/smoke-godot.sh`
  240 帧为 `pictures=4 sprites=4`，全部 Godot 回归脚本通过；
  `cargo test -q --workspace` 运行至既有本地存档状态相关的
  `m17_ui_regressions::night_message_click_is_not_eaten_by_parallel_pollers`
  失败；已执行套件均通过，其余套件因 cargo 提前中止未执行。该用例与
  本轮打包脚本改动无关。

发布状态：未创建或推送 `v0.1.3` tag，未创建/编辑 GitHub Release，未上传
任何发布资产；GitHub latest 仍为 `v0.1.2`。

### 8.17 `bee519fe` 收口后的 0.1.3 三端标准包（2026-12-01，未发布）

本节取代 §8.15/§8.16 作为当前 0.1.3 本地验收基线。代码提交为
`ecad6f8`（`fix(release): close bee519fe review and bump package builds`）；
屏幕方向配置移除固定覆盖的提交为 `8f162ec`。Windows/Android 包从含该
配置的工作树构建，iOS 在 `8f162ec` 上重跑 CI；
Android `versionCode=7`、iOS build `6`，版本名均为 `0.1.3`。

三端均使用 aggressive 定制模板与同一份 manifest 剪枝
`standard-delta` 媒体源（733 个文件、88,739,542 B staging、342 个
`WOLFDLT1` mode-1 patch、60 个 base）。最终 `media.pak` 均为
82,949,312 B / SHA-256
`8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`。

| 平台 | 定制模板 | 字节数 | SHA-256 |
|---|---|---:|---|
| Windows | `godot_windows_template_release_x86_64.exe` | 52,120,576 | `1aaad3f70f4e65b1017ef8ed9d1801209c6a09168a53dcae9761cd097793731e` |
| Android | `android_release.apk` | 21,775,866 | `82120c5bb24031510476b873b76fb105f96c6f6cb6e2a5bd884831cde322566d` |
| iOS | `ios.zip`（CI run `46681273441`） | 245,850,781 | `a50a094d4a039657ca793419ab8081b44f02336f22517eaeb765366a1b1267ea` |

Android 模板内引擎为
`12f6a51ec8bf6f99184531d9bee7f5306d20204b526bfab41cb62d741803fe9d`；
导出 APK 内 `lib/arm64-v8a/libgodot_android.so` 与该哈希逐字节一致。
iOS CI artifact ZIP 的 SHA-256 为
`6f7d4bc43d58f0423924c6140662a858be7a4c466c47a7c3cdfc025cbb328b58`，
已解压并把新 `ios.zip` 放回本地模板目录。

**最终产物**

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `work/out/dist/godot/0.1.3/Imouto Life.exe` | 52,488,464 | `275530b4b7d3cde65f6e0699330acab3e74b0d57967aeb7cba625ab4539e3cd0` |
| `work/out/dist/godot/0.1.3/bin/wolf_gdext.dll` | 2,448,384 | `955eff78696ca9dd25466fd771e6b2bcf756ab36cc72309a0fc12db5d36d358c` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64.zip` | 111,513,450 | `471684a7adb12d7069cca3debcb36340b3cc789d9e895df31b6d441fe5bf9c03` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64-setup.exe` | 104,309,094 | `47d354aee96e75940a9124fe55e383757b9ea2d2e58b069cbe9a69d7f60c9254` |
| `work/out/dist/android/0.1.3/ImoutoLife-0.1.3-android-arm64.apk` | 107,981,129 | `2294a922af5de2d8d59db5e5fdf6401c4b3ef5e8e1c578d0f3ea7e5c4917d862` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa` | 26,556,707 | `64171c9e7ed0d1b38028f2c8fb0d84362f6f7108c551a540754d979dfebd239b` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 129,732,647 | `36200dbe40c7a0221ce42e2316eb711a28f4c492570a0e415d66675990303a82` |

Android 包内 `assets/android_data/media.pak.blob.cfb` 为
82,949,312 B / `8761e605...`；`libwolf_gdext.so` 为 2,271,696 B /
`4c4ee6a3a11cc4e4e3a1f4567da7ff9c570ae92b648e51d99b759884a3dfd40a`。

**验证**

- Windows 成品 `--headless --quit-after 180` 返回 0，日志为
  `Godot Engine v4.7.2.stable.custom_build`、`[build v0.1.3]`；
  `FileVersion/ProductVersion=0.1.3.0`；ZIP 28 个 entry / 22 个文件，
  `zipfile.testzip()` 与内层 `checksums.txt` 通过；NSIS 为 25 个文件 /
  150,573,085 B 解压后内容，`7z t` 报告 Everything is Ok。
- Android `aapt2 dump badging` 为
  `versionCode=7` / `versionName=0.1.3` / arm64-v8a；`apksigner` v2/v3
  通过，证书 SHA-256
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`；
  `zipalign -c -P 16 -v 4` 与 `verify-apk --require-so` 通过。
- iOS full IPA 的 `Info.plist` 为 0.1.3 / build 6，Bundle ID
  `com.inusuku.imoutolife`，最低 iOS 15.0；`Data/Save` 仅
  `System.sav`，Noto 字体存在，`Data/media.pak` 哈希与 Windows/Android
  一致；主可执行文件为 arm64（Mach-O `cffaedfe`）、权限 `0755`，
  38 个 ZIP entry，CRC 通过；更新后的 `SHA256SUMS.txt` 两行均校验通过。
- `tools/package_tui.py --profile verify` 为
  `checked=22 missing=14 failed=0 hashed=29`；missing 均来自本轮未构建的
  CLI/playable 产物。
- `cargo fmt --all -- --check`、Clippy、`git diff --check` 与
  Godot smoke 通过；workspace 测试仅剩 23 个既有 `SaveData01` 夹具漂移
  target。

**发布状态**：仅构建本地包与 Actions artifact；未创建或推送 `v0.1.3`
tag，未创建/编辑 GitHub Release，未上传任何发布资产。iOS 仍为无签名 IPA，
需要用户自行重签后真机验证。

### 8.18 横屏传感器整改后的 0.1.3 三端标准包（2026-12-02，pre-release 已发布）

本节取代 §8.17 作为当前 0.1.3 本地验收基线。代码提交 `d122fb5`
（`fix(godot): enable sensor landscape on mobile`）；Android
`versionCode=8`、iOS build `7`，版本名均为 `0.1.3`。

`godot/project.godot` 现显式设置
`window/handheld/orientation=4`；Android/iOS 打包预检要求该行逐字存在，
Godot smoke 同步校验 ProjectSettings。三端继续使用 aggressive 定制模板
与同一份 manifest 剪枝 `standard-delta` 媒体源，最终 `media.pak` 为
82,949,312 B / SHA-256
`8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`。

| 平台 | 定制模板 | 字节数 | SHA-256 |
|---|---|---:|---|
| Windows | `godot_windows_template_release_x86_64.exe` | 52,120,576 | `1aaad3f70f4e65b1017ef8ed9d1801209c6a09168a53dcae9761cd097793731e` |
| Android | `android_release.apk` | 21,775,866 | `82120c5bb24031510476b873b76fb105f96c6f6cb6e2a5bd884831cde322566d` |
| iOS | `ios.zip`（CI run `46850229447`） | 245,850,988 | `12f993260944174118e49cd3866429ac73b8e2dc684392b508ddbc68ed47b8b6` |

iOS custom-template artifact ZIP 为 241,947,258 B /
`0e439a79e2657cbcca7a1def735b14d58f2d021049657cd757bc2d46bf95dfa1`；
engine-only artifact ZIP 为 26,470,781 B /
`babc60110e68a63483899e57e2b1cbe7f6c118d721d41a75334ce723a7151947`。

**最终产物**

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| `work/out/dist/godot/0.1.3/Imouto Life.exe` | 52,488,704 | `9c01d8a42bb19cbd0a45fdeb92bbd4c21c8a2043095a825688f56a5f99226640` |
| `work/out/dist/godot/0.1.3/bin/wolf_gdext.dll` | 2,448,384 | `955eff78696ca9dd25466fd771e6b2bcf756ab36cc72309a0fc12db5d36d358c` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64.zip` | 111,513,534 | `a0b64eaa19f0537da17d4680eaf7d7f0bb0850d75a3c2cb1fdf2c17a79642409` |
| `work/out/dist/godot/ImoutoLife-0.1.3-windows-amd64-setup.exe` | 104,319,622 | `b1ec92fa9b222331e99970ed9e4aa31c9d4584946cce0f5d5a036940d2ba397f` |
| `work/out/dist/android/0.1.3/ImoutoLife-0.1.3-android-arm64.apk` | 107,981,129 | `46890eddfe4a219c12e93853e539dee56944d69e98ea1ecceab67c084d153d5c` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa`（仅本地） | 26,556,844 | `255784d6d6ea178f356f0261ddf1e2827804b68e8c4672298b74e176a9068116` |
| `work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 129,732,784 | `5f5867dfbbd2dd877be4438d2ffa3e6f3976b95d289437ccf8d8e49be1bb2d6c` |

**验证**

- Windows 成品 `--headless --quit-after 180` 返回 0，日志为
  `Godot Engine v4.7.2.stable.custom_build`、`[build v0.1.3]`；
  ZIP CRC 通过，便携 ZIP 28 个 entry。
- Android `aapt2 dump badging` 为
  `versionCode=8` / `versionName=0.1.3` / arm64-v8a；
  `aapt2 dump xmltree` 的 `screenOrientation=11`。Godot 4.7 的
  `DisplayServer.SCREEN_SENSOR_LANDSCAPE` 在 Android 端映射为
  `ActivityInfo.SCREEN_ORIENTATION_USER_LANDSCAPE`（11），不是旧式
  单向 `landscape`（0）；自动旋转开启时支持左右横屏。`apksigner`
  v2/v3、证书 SHA-256
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`、
  `zipalign -c -P 16 -v 4`、`verify-apk --require-so` 均通过；
  APK 内 `media.pak.blob.cfb` 哈希与三端一致。
- iOS full IPA 的 `Info.plist` 为 0.1.3 / build 7，Bundle ID
  `com.inusuku.imoutolife`，最低 iOS 15.0；iPhone 与 iPad 的
  `UISupportedInterfaceOrientations` 均为
  `LandscapeLeft` + `LandscapeRight`，无 portrait；`Data/Save` 仅
  `System.sav`，Noto 字体存在，`Data/media.pak` 哈希一致；主可执行文件
  为 arm64 Mach-O、权限 `0755`，IPA ZIP CRC 通过；两行
  `SHA256SUMS.txt` 均已复核。
- `tools/package_tui.py --profile verify` 为
  `checked=22 missing=14 failed=0 hashed=29`；missing 均来自未构建的
  CLI/playable 产物。
- `cargo fmt --all -- --check`、Clippy、`git diff --check`、脚本语法与
  Godot smoke 通过；完整 workspace 测试仍有既有存档/UI 夹具漂移。

iOS workflow 已按 `tools/build-godot-template.sh` 的 SHA-256 引入
Actions cache；缓存未命中时先校验并复用上一轮成功 artifact，再写入缓存。
命中时跳过 aggressive 模板编译，仅重建 GDExtension 与游戏导出。当前 run
`46850229447` 发生在缓存合入前，仍为全量构建。

**发布状态**：已发布 GitHub pre-release `v0.1.3`，Release ID
`466378645`，tag 指向 `c6335b8`，共 5 个资产（四个平台包 +
`SHA256SUMS.txt`）。iOS engine-only IPA 已从 Release 撤下，后续也不再
作为发布资产上传；Actions artifact 仍仅用于本地注入 Data。发布地址：
https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases/tag/v0.1.3 。
每个资产的远端大小与 SHA-256 已逐项匹配本地结果，公共
`SHA256SUMS.txt`（415 B / SHA-256
`b60f0e1068b8203c426a1678e31e86c47009692648266d48790a96cd38d0dfd8`）
下载内容一致。因标记为 pre-release，`v0.1.2` 仍为 latest 正式版。
iOS 仍为无签名 IPA，需要用户自行重签后真机验证。

### 8.19 0.1.4 最终发布（2026-12-13，已正式发布）

本节取代 §8.18 作为当前**正式发布基线**。版本四处同步提升到 `0.1.4`：
`Cargo.toml` `[workspace.package].version`、`godot/export_presets.cfg`
（Windows `0.1.4.0` / Android `versionCode=9` / iOS `short_version=0.1.4`、
`version=8`）、`godot/scripts/GameView.gd` 的 `APP_VERSION_FALLBACK`，
以及 `Cargo.lock`。三端统一 `standard-lossless` 的 `WOLFDLT1` v2 媒体包
（staging 733 文件 / 113,002,637 B → 70,907,383 B，-37.25%；
`media.pak` 69,887,520 B / 66.65 MiB，严格 `T=0` 无损校验通过）。

**产物**

| 平台 | 文件 | 字节 | SHA-256 |
|---|---|---:|---|
| Windows | `work/out/dist/godot/0.1.4/Imouto Life.exe` | 52,584,520 | 见包内 `checksums.txt` |
| Windows | `work/out/dist/godot/0.1.4/bin/wolf_gdext.dll` | 2,471,936 | 同上 |
| Windows | `ImoutoLife-0.1.4-windows-amd64.zip` | 98,549,673 | `a1145b2c6e387b716ef5bed7ceff57c5e8028aa42429e11206697e050193c2b2` |
| Windows | `ImoutoLife-0.1.4-windows-amd64-setup.exe` | 91,193,509 | `48a676a03d923123d1c12650f33e303f84c5162b35122acb97e05a754cf014d3` |
| Android | `ImoutoLife-0.1.4-android-arm64.apk`（正式 release 证书） | 95,043,574 | `0efee425fc894f051511e1cb3a50edac3eb7f4e0ff3ee6c5d2cc57fbf32521e6` |
| iOS | `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（engine-only，仅本地注入输入） | 26,647,365 | `869b7920d2b8bf54e7970da74d4af4de88725d78b38704dde1bcb1b9b6e1dff9` |
| iOS | `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（full Data 注入版，**已发布**） | 116,761,513 | `2d25985a87adcb1989e8f0b4e235e2c31290b9cc04edd6fac674f263664af395` |

- **Android**：签名证书 SHA-256
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`，与 0.1.3
  正式包同一证书，可直接覆盖升级；`versionCode=9` / `versionName=0.1.4`、
  minSdk 24 / targetSdk 36、`libwolf_gdext.so` 2,293,752 B；
  `verify-apk --require-so` 与 `release_audit` 均通过。
- **iOS**：`Info.plist` 为 `0.1.4` / build `8`，Bundle ID `com.inusuku.imoutolife`，
  最低 iOS 15.0，iPhone/iPad 仅左右横屏；含 `Data/BasicData/` 9 文件、
  `Data/MapData/` 5 图、干净 `Data/Save/System.sav`、`Data/media.pak`
  69,887,520 B 与 `Data/NotoSansCJKsc-Bold.otf` 17,002,248 B；38 个 ZIP 条目
  CRC 全通过，`release_audit.py --platform ios` 输出
  `RELEASE_AUDIT_OK files=2 bytes=116761619 archives=1 hashed=1`。
- **验证**：`cargo fmt --all -- --check`、Clippy 通过；
  `bash tools/smoke-godot.sh` exit 0（`pictures=4 sprites=4`、
  `app_version_fallback=0.1.4`）；`wolf-cli verify` **PASS 64 / 1 SKIP**；
  TUI `verify` 为 Windows checked=7 / CLI checked=3 / playable checked=4，
  missing=0、failed=0。

**发布状态**：annotated tag `v0.1.4` → `9486630`，GitHub Release `480244829`
（设为 Latest），上传 5 个资产（Windows Setup/ZIP、Android 正式签名 APK、
iOS **full IPA** 与 `SHA256SUMS.txt`）。**iOS engine-only IPA 未挂到任何 Release**，
仅保留在 `work/out/ios-actions/` 作注入输入。完整记录见
[`docs/milestones/M9_PACKAGE_0.1.4.md`](../milestones/M9_PACKAGE_0.1.4.md)。

### 8.20 0.1.5 预发布线（2026-12-21，未发版）

0.1.5 是 **性能与加固线**，截至 2026-12-23 **未发版**：无 tag、无 GitHub Release、
未上传任何资产。版本源（`Cargo.toml` / `export_presets.cfg` / `APP_VERSION_FALLBACK`）
**仍是 `0.1.4`**；本轮打包用 `--version 0.1.5` 由
`tools/package/export_preset_template.py` 在导出前临时改写预设版本字段，
退出时由 trap 恢复，避免预设为 `0.1.4.0` 时打包中止。

**定制模板瘦身（`4.7.2-aggressive`，2026-12-20）**

| 平台 | 模板 | 旧 | 新 | 变化 |
|---|---|---:|---:|---:|
| Windows | `godot_windows_template_release_x86_64.exe` | 52,120,576 B | 40,628,224 B | -11.5 MB / -22.1% |
| Android | `android_release.apk` | 21,775,866 B | 17,673,150 B | -4.1 MB / -18.8% |
| iOS | `ios.zip`（CI run #18 `50586839072`，模板哈希 `af388a94f2f9a257`） | 245,850,610 B | 226,600,724 B | -19.2 MB / -7.8% |

**本地产物（未发布）**

| 平台 | 文件 | 字节 | SHA-256 |
|---|---|---:|---|
| Windows | `ImoutoLife-0.1.5-windows-amd64.zip` | 93,703,769 | `5b3e1ffb…` |
| Windows | `ImoutoLife-0.1.5-windows-amd64-setup.exe` | 88,206,363 | `9636abd4…` |
| Android | `work/out/dist/android/0.1.5-fontsubset/ImoutoLife-0.1.5-android-arm64.apk` | 91,713,408 | 内含 `Lolita.ttf.blob=772,332 B`，APK 摘要 `3dd3e04b…` |
| iOS | `work/out/ios-actions/ImoutoLife-0.1.5-ios-arm64-unsigned-engine.ipa`（**engine-only，禁止上传**） | 20,873,770 | `29549f01…` |
| iOS | `work/out/dist/ios/0.1.5/ImoutoLife-0.1.5-ios-arm64-unsigned.ipa`（full IPA） | 110,987,807 | `204f0706…` |

- **Windows**：用当前源码、64 MiB 桌面默认缓存、`4.7.2-aggressive` 模板、
  子集 `work/Data/Lolita.ttf` 与干净零售 `work/out/retail_saves/System.sav`
  重建 `work/out/dist/godot/0.1.5`；`Data/Save` 仅 `System.sav`、
  `Data/Lolita.ttf` 772,332 B，包内 `Imouto Life.exe` 41,098,648 B、
  `bin/wolf_gdext.dll` 2,671,616 B；内部 22 项与 ZIP/Setup 2 项 SHA-256 复验通过，
  `release_audit --dist --platform windows` 输出 `RELEASE_AUDIT_OK files=23`。
- **Android**：上表为**字体子集**候选包；已安装手机上的仍是旧全量字体包，
  正式批次需安装子集 APK 后重新核对标题/恢复弹窗截图与 TTI/PSS，
  不能把旧包数字当作最终值。
- **iOS**：engine-only IPA 来自 Actions run **#19** `50591517847`
  （`3590f72` 修复 engine-only 审计用 `--platform generic`），命中模板缓存
  `af388a94f2f9a257`，8m12s 全绿；较 0.1.4 的 26,647,365 B 减少
  5.8 MB / 21.7%。**engine-only 只作本地注入输入，禁止上传任何发布资产**；
  对外只允许 full IPA。

**离线门禁**：`cargo fmt --all -- --check`、Clippy（`--all-targets -D warnings`）、
隔离数据根的 workspace 测试全绿；`bash tools/smoke-godot.sh` **27 套**全绿 exit 0；
`wolf-cli verify` **PASS 64 / 1 SKIP**；`release_audit.py --repo-scan` `leaks=0`；
`tools` 49/49、`tools/package` 71/71；子集字体门禁输出 `CJK gate PASS` 与
`bundled Lolita.ttf PASS`。

**未完成 / 待实机验证**：Android 子集包安装复验；PC 侧 S3a/S3b 1% Low 与夜间 UI
延迟仍需真实 GL 窗口 10 秒探针实测；iOS 仍为无签名 IPA，需用户自行重签。
0.1.5 的性能与加固明细见
[`docs/milestones/M10_PERF_0.1.5.md`](../milestones/M10_PERF_0.1.5.md)。

