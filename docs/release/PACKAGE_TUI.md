# 打包控制台（TUI / CLI）

`tools/package_tui.py` 是现有打包脚本的统一入口，仿照姊妹作的
`release_tui.py`，但只用 Python 3.9+ 标准库。它不复制任何打包逻辑：真正的
导出、媒体打包、NSIS 与签名仍由 `tools/package*.sh` 完成。

## 1. 启动

Windows 双击：

```text
tools\package_tui.bat
```

终端 / CI：

```bash
cd "$(git rev-parse --show-toplevel)"
python tools/package_tui.py
python tools/package_tui.py --list
```

无参数进入交互菜单；菜单会显示版本、主机、数据根与 Godot 状态。
`package_tui.bat` 结束时会暂停，便于双击查看结果；加 `--no-pause` 关闭。

## 2. Profile

| profile | 产物 | 前置条件 |
| --- | --- | --- |
| `cli` | `work/out/dist/<version>/` 诊断 CLI 包 | Rust 工具链 |
| `playable` | `work/out/dist/<version>-playable/` 可双击完整包 | `work/Data`、Rust |
| `godot` | `work/out/dist/godot/<version>/` + zip/setup（standard-delta） | Godot 4.7.x、NSIS、`work/Data`、aggressive Windows 模板 |
| `godot-slim` | `work/out/dist/godot-slim/<version>/` + zip/setup | 同上，另需 WebP 工具 |
| `android` | `work/out/dist/android/<version>/*.apk`（standard-delta） | aggressive Android 模板、JDK、NDK、`work/Data` |
| `android-slim` | `work/out/dist/android-slim/<version>/*.apk` | 同上，另需 WebP 工具 |
| `ios` | `work/out/dist/ios/<version>/*.ipa` | macOS + Xcode + aggressive iOS 模板 |
| `ios-inject` | 指定输出 IPA | engine-only IPA、`work/Data` |
| `windows-all` | 依次执行 playable、godot、godot-slim | 同各 profile |
| `all` | 全部 Windows/Android；macOS 追加 iOS | 同各 profile |
| `verify` | 不构建，只校验已有产物 | Python 标准库 |

Android profile 沿用 `tools/package-android.sh` 的默认 debug 签名，适合本地
安装；正式 release 签名请直接使用底层脚本的 `--release --keystore ...`。
本工具不保存、不打印任何口令。

Android 预检会在 `JAVA_HOME` / `JAVA21_HOME`、常见 Windows JDK 安装根、
`ANDROID_NDK_HOME` / `ANDROID_SDK_ROOT`、Android SDK 的 `ndk/` 目录与
已挂载盘符的 `ProgramData/android-sdk` 中探测 JDK 与 NDK；显式环境变量
仍优先。

Windows/Android 标准 profile 会优先复用
`work/out/delta/<version>/media-src`，并把已构建的
`work/out/godot-template/out/*-aggressive/` 模板通过 `--template` 传给
底层脚本；slim profile 不变。若模板或 delta 源不存在，底层脚本仍可按其
默认路径生成，CLI 会显示实际命令。

## 3. 常用命令

```bash
# 只列出 profile
python tools/package_tui.py --list

# 只打印命令并做预检（不会构建或复制大文件）
python tools/package_tui.py --profile cli --dry-run
python tools/package_tui.py --profile godot --dry-run
python tools/package_tui.py --profile all --dry-run

# 构建单个渠道并在结束后校验
python tools/package_tui.py --profile playable --yes --verify

# Windows 三连：playable + Godot 标准/精简
python tools/package_tui.py --profile windows-all --yes --verify

# 复用已有 release 产物
python tools/package_tui.py --profile godot --skip-build --yes

# 覆盖已有输出目录
python tools/package_tui.py --profile godot --force --yes

# Windows 上向 CI 产出的 engine-only IPA 注入私有 Data
# 默认自动选择 work/out/dist/godot/<version>/Data（其次 godot-slim）；
# 也可显式传 --data-root 指定已含 media.pak 的 Data。
python tools/package_tui.py --profile ios-inject \
  --ios-ipa work/out/ios-actions/engine-ipa-extracted/ImoutoLife-0.1.3-ios-arm64-unsigned.ipa \
  --ios-out work/out/dist/ios/0.1.3/ImoutoLife-0.1.3-ios-arm64-unsigned.ipa \
  --ios-font work/out/ios-fonts/NotoSansCJKsc-Bold.otf \
  --yes

# 只校验现有产物
python tools/package_tui.py --profile verify
```

非交互环境执行实际打包必须带 `--yes`，避免 CI 里误触长时间构建。
`--dry-run` 不需要确认。

## 4. 日志与校验

每次实际执行（以及支持原生 `--dry-run` 的脚本预检）都会写入：

```text
work/out/package-logs/<YYYYmmdd-HHMMSS>-<profile>.log
```

日志同时回显到终端，失败时保留完整输出。`work/` 已被 git 忽略。

`--verify` / `profile verify` 检查：

- 预期文件是否存在、是否为空；
- Windows `.exe` / `.dll` 是否有 `MZ` 头；
- `.zip` / `.apk` / `.ipa` 是否是 ZIP 容器；
- `checksums.txt` / `SHA256SUMS.txt` 能否解析、路径是否逃逸、SHA-256 是否一致。

校验只读文件，不启动游戏窗口、不模拟按键、不抢前台。

## 5. 与底层脚本的关系

| profile | 底层命令 |
| --- | --- |
| `cli` | `bash tools/package.sh --version V ...` |
| `playable` | `bash tools/package-playable.sh --version V --data-root DIR ...` |
| `godot` | `bash tools/package-godot.sh --version V --data-root DIR --delta [--delta-src ...] [--template ...] ...` |
| `godot-slim` | 同上加 `--slim` |
| `android` | `bash tools/package-android.sh --version V --data-root DIR --delta [--delta-src ...] [--template ...] ...` |
| `android-slim` | 同上加 `--slim` |
| `ios` | `bash tools/package-ios.sh --unsigned [--template ...] ...` |
| `ios-inject` | `bash tools/inject-ios-data.sh <ipa> <Data> --out ...` |

因此底层脚本新增选项时，应同步在 `tools/package_tui.py` 的
`build_commands()` 中透传；产物校验路径集中在 `archive_specs()`。

## 6. 限制

- `all` 的 `--dry-run` 只打印完整命令计划，不逐个执行底层 dry-run，以免
  重复扫描 175 MB 数据；需要脚本级预检时请单独运行对应 profile。
- `windows-all --dry-run` 会依次执行三个底层脚本的原生 dry-run，属于真实
  预检；只想看命令计划时用 `--profile all --dry-run`。
- `ios` 只在 macOS 上可实际执行；Windows 使用 CI 产出的 engine-only IPA
  配合 `ios-inject`。
- 本工具不管理 GitHub Release、tag 或上传，只负责本地打包与校验。
