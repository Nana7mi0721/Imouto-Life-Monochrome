# iOS 构建与签名安装

本页描述纯 Rust `wolf-shell` iOS Metal 壳构建流程：默认由 GitHub Actions（`.github/workflows/ios-shell-unsigned.yml`）在 `macos-15` runner 上通过 XcodeGen + `xcodebuild` 产出不含游戏数据的 engine-only unsigned IPA；`tools/package_tui.py --profile ios` 可一键触发/下载并在本地通过 `tools/package/ios_inject_data.py` 流式注入 Data 生成可重签 full IPA，最后由 Sideloadly 使用自己的 Apple ID 重签名并安装。`tools/package-shell-ios.sh` 在本机 macOS 上运行仅作为维护兜底，不是 TUI 的默认路径。

> **历史 Godot iOS 流水线归档**：原 Godot 4.7.2 / `wolf-gdext` iOS 构建脚本与模板（`ios-unsigned.yml`、`package-ios.sh`、`build-ios.sh`、`build-godot-template.sh`、`GODOT_TEMPLATE.md` 等）已于 Wave 1（`b8a6592`）从 git 移除并归档至本地备份 `work/backup/godot-legacy-c98fc04/`。本文 §10–§16 保留为 Godot 时期（0.1.1–0.1.5）的历史构建记录。

> **数据权利边界与发布红线**：`work/Data` 与本作媒体/字体属于原权利方。仓库不提交 `Data/`、`NotoSansCJKsc-Bold.otf` 或 IPA 二进制。**engine-only IPA 仅作内部 CI 构建与本地注入输入，禁止上传 GitHub Release 或任何面向用户的发布资产；对外只允许已注入 Data 的 full IPA。**

## 1. 固定参数（纯 Rust `ios-shell/`）

iOS 宿主工程位于 `ios-shell/`（由 XcodeGen 根据 `ios-shell/project.yml` 动态生成，禁止提交 `.xcodeproj`；宿主入口 `Sources/main.m` 仅调用 `wolf_shell_ios_main()`，显示与帧率契约见 [../IOS_METAL_SHELL.md](../IOS_METAL_SHELL.md)）：

| 项目 | 值 |
| --- | --- |
| 设备族 | iPhone + iPad（`TARGETED_DEVICE_FAMILY: "1,2"`） |
| 方向 | 仅左右横屏（`UIInterfaceOrientationLandscapeLeft` / `Right`） |
| 高刷支持 | `CADisableMinimumFrameDurationOnPhone=true`（ProMotion 开放 `60/80/120 Hz`，默认 `60 Hz`） |
| Bundle ID | `com.inusuku.imoutolife` |
| 最低 iOS | `15.0` |
| 架构 | `arm64` |
| 图标 | `ios-shell/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png` |
| Rust 静态库 | `libwolf_shell.a`（`-force_load`，`tools/build-shell-ios.sh --profile release-dist`） |
| 文件访问 | Files App 与 iTunes 文件共享开启，便于私有存档备份 |

iOS 不允许应用主动关闭自身，因此 iOS 版标题菜单只保留“开始游戏/读取存档”，不显示桌面版的“退出游戏”。退出第三张按钮图与第三行命中区由游戏层同步移除；用户仍按系统方式（底部上滑）离开应用。

## 2. CI：产出 engine-only IPA（仅内部 artifact）

`.github/workflows/ios-shell-unsigned.yml` 支持 `workflow_dispatch`，inputs：

| input | 说明 |
| --- | --- |
| `version` | 可选；留空读取 `Cargo.toml` 的 `[workspace.package].version` |
| `request_id` | 可选；写入 run 标题，供 `ios_actions.py` 精确定位本次 run |

工作流在 `macos-15` 上执行：

1. 校验版本号并安装 Python 3.11、Rust `aarch64-apple-ios` target 与 `xcodegen`；
2. 复用 Cargo registry / host debug / iOS arm64 target 缓存；
3. 运行 `WOLF_RENDER_BACKEND=metal cargo test -p wolf-render` 验证 Metal 渲染；
4. `bash tools/build-shell-ios.sh --profile release-dist` 产出 `libwolf_shell.a`；
5. `bash tools/package-shell-ios.sh --version <version> --out-dir work/out/dist/shell-ios/<version> --skip-build` 经 XcodeGen + 无签名 `xcodebuild` 生成 `ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa` 与 `SHA256SUMS.txt`；
6. `python3 tools/release_audit.py --platform ios-shell --dist work/out/dist/shell-ios/<version>` 审计 engine-only 载荷；
7. 上传内部 artifact `ImoutoLife-<version>-shell-ios-arm64-unsigned`（保留 14 天，**禁止上传到 Release**）。

CI **不包含** `Data/` 或字体。下载后请放到本地 `work/out/`，不要把 IPA 提交进 git。

### 一键触发、下载并在本地注入（推荐）

在 Windows 或 macOS 仓库根目录：

```powershell
py -3 tools\package_tui.py --profile ios --dry-run
py -3 tools\package_tui.py --profile ios --yes
```

TUI 会调用 `tools/package/ios_actions.py`：

1. 触发 `ios-shell-unsigned.yml`，传入版本、构建号、请求 ID 和完整 Git SHA。只接受工作流路径、引用、提交和请求标题全部匹配的唯一运行。中断后保留 `work/out/ios-actions/runs/<id>.json`，用相同版本和提交配合 `--ios-run-id <id>` 续跑。
2. 校验 artifact digest、`SHA256SUMS.txt`、ZIP CRC 和包内身份，下载到 `work/out/ios-actions/ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa`。保留旁边的 `.ipa.json`，本地注入前会重新比对运行记录、下载文件和主程序摘要。
3. 调用 `tools/package/ios_inject_data.py`（流式注入，`media.pak` 及已压缩媒体采用 `ZIP_STORED`，拒绝本地 `SaveData*.sav`），与自动探测的 `work/out/ios-fonts/NotoSansCJKsc-Bold.otf` 注入 engine-only IPA，写出可重签 full IPA 到 `work/out/dist/shell-ios/<version>/ImoutoLife-<version>-shell-ios-arm64-full.ipa` 并更新 `SHA256SUMS.txt`。

artifact 下载优先使用本机 RayBurst（若已安装/配置且可达）：先尝试 Aria2 JSON-RPC（默认 `127.0.0.1:29100`），再尝试 Extension API（默认 `127.0.0.1:29110`）；配置缺失、不可达、取消、超时或失败时自动回退内置 HTTP。配置来源优先级：`config.json` 自动探测 → 未跟踪的 `work/out/rayburst.json`（TUI 菜单 `[r]` 可写入，仅当前用户可读）→ `RAYBURST_*` / `LWSMF_RAYBURST_*` 环境变量 → `--rayburst-port` / `--rayburst-rpc-port` / `--rayburst-dir`。`--no-rayburst` 可强制使用内置 HTTP。

凭据按 `GH_TOKEN` → `GITHUB_TOKEN` → `work/out/github_token.txt` → `gh auth token` → `git credential fill` 顺序自动尝试；dispatch 需要 Actions 写权限（classic PAT 需 `repo` + `workflow`，fine-grained PAT 需 Actions read/write 与 Contents read）。helper 只用 Python 标准库，不依赖本机 `gh`、`jq` 或 `unzip`。也可单独运行 helper：

```bash
python tools/package/ios_actions.py --version 0.1.5 --ref master --dry-run
python tools/package/ios_actions.py --version 0.1.5 --ref master
```

## 3. macOS 本地打包（维护兜底）

> `tools/package_tui.py --profile ios` 默认使用 GitHub Actions + 本地注入，**不会**在 macOS 本机调用本节脚本。仅当维护者需要离线诊断或验证 CI 变更时才使用本节流程。

前置条件：macOS、Xcode（命令行工具已选好）、`xcodegen`、Rust 的 `aarch64-apple-ios` target。

```bash
cd "$(git rev-parse --show-toplevel)"
source tools/env.sh >/dev/null 2>&1

bash tools/build-shell-ios.sh --profile release-dist
bash tools/package-shell-ios.sh --skip-build
```

产物位于 `work/out/dist/shell-ios/<version>/`：

```text
ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa   # engine-only，仅本地注入输入
SHA256SUMS.txt
```

也可以直接用 `--lib <dir-or-a>` 指定预编译 `libwolf_shell.a`，或用 `--app-dir <dir>` 打包现有 `.app` 目录；`--dry-run` 仅校验参数并打印步骤。

## 4. Windows / 跨平台：向 IPA 流式注入 Data

注入步骤不需要 `zip` 命令，直接使用 Python 3 `zipfile` 流式写入。输入必须是尚未签名的 engine-only IPA；**必须在 Sideloadly 签名之前注入**，否则注入会使已有签名失效。

推荐直接使用 TUI `ios-inject` profile：

```powershell
py -3 tools\package_tui.py --profile ios-inject `
  --ios-ipa work/out/ios-actions/ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa `
  --ios-out work/out/dist/shell-ios/0.1.5/ImoutoLife-0.1.5-shell-ios-arm64-full.ipa `
  --yes
```

或直接调用 `tools/package/ios_inject_data.py`（无需 Bash）：

```bash
python tools/package/ios_inject_data.py \
  "work/out/ios-actions/ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa" \
  "work/out/dist/shell/0.1.5/ImoutoLife-0.1.5-shell-windows-amd64/Data" \
  --font "work/out/ios-fonts/NotoSansCJKsc-Bold.otf" \
  --out "work/out/dist/shell-ios/0.1.5/ImoutoLife-0.1.5-shell-ios-arm64-full.ipa"
```

如需在注入前自动从发行清单重新 staging 并运行 `clean-data` 文本清洗，使用 Bash 封装 `tools/inject-ios-data.sh`：

```bash
bash tools/inject-ios-data.sh \
  "work/out/ios-actions/ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa" \
  "work/out/dist/shell/0.1.5/ImoutoLife-0.1.5-shell-windows-amd64/Data" \
  --font "work/out/ios-fonts/NotoSansCJKsc-Bold.otf" \
  --out "work/out/dist/shell-ios/0.1.5/ImoutoLife-0.1.5-shell-ios-arm64-full.ipa"
```

注入器行为：

- 拒绝绝对路径、反斜杠、盘符、`..` 路径穿越、多个 `Payload/*.app` 与任何本地编号存档（`SaveData*.sav`）；
- 按 `release-data.manifest` 校验允许列表，仅放入明文发行文件、`media.pak` 与干净 `Save/System.sav`；
- `media.pak` 以及 `.ogg`/`.mp3`/`.wav`/`.webp`/`.png`/`.jpg`/`.jpeg`/`.ipa`/`.zip` 使用 `ZIP_STORED` 直存，避免二次压缩与解压开销；
- 可选把字体写成 `<app>/Data/NotoSansCJKsc-Bold.otf`；
- 原 IPA 中的符号链接条目按原字节复制，不依赖 Windows 创建符号链接权限；
- 原条目的 Unix mode 通过 `ZipInfo.external_attr` 保留（可执行位不丢失）；
- 完整包命名为 `ImoutoLife-<version>-shell-ios-arm64-full.ipa`；`tools/release_audit.py --platform ios` 校验 Mach-O arm64、完整 Data 和载荷卫生，并拦截 engine-only IPA 及个人材料。内部无数据包使用 `--platform ios-shell` 单独审计。

Windows、Android、iOS 三端统一使用同一份 `standard-lossless` `media.pak` 媒体契约（早期 `0.1.1`/`0.1.2` 的独立 slim 变体已退役，不再产出）。

## 5. Sideloadly 签名与安装

1. 在 Windows 安装 Apple 设备驱动（iTunes/Apple Devices）和 Sideloadly，USB 连接
   iPhone/iPad，解锁并选择“信任此电脑”。
2. 把当前版本已审计的 `ImoutoLife-<version>-shell-ios-arm64-full.ipa` 拖入 Sideloadly；不要使用名称含 `unsigned` 的内部 engine-only 包。本文后半部的旧文件名仅是历史发行记录。
3. 输入自己的 Apple ID，按提示完成免费开发者签名；不要使用他人的账号。
4. 选择设备并开始安装。若系统要求开发者模式，按下一节开启后重试。
5. 安装完成后首次启动可能提示“不受信任的开发者”，按下一节信任证书。

免费 Apple ID 的常见限制（Apple 可能调整，以 Sideloadly/Xcode 提示为准）：

- 签名通常 **7 天后过期**，过期后 App 无法启动；用同一 Apple ID、同一 Bundle ID
  覆盖签名可继续使用，操作前仍建议备份存档。
- 免费配置通常限制为 **3 台设备**，同一设备上并行自签 App 数量也有限。达到上限时
  需要撤销旧设备/App 或等待配额恢复。
- 这不是 App Store 分发，不能替代正式签名、TestFlight 或企业证书。

## 6. 开发者模式与证书信任

**开发者模式（iOS 16+）**：设置 → 隐私与安全性 → 开发者模式 → 打开 → 重启设备 →
重启后再次确认。若入口未出现，先连接 Sideloadly/Xcode 尝试安装一次，或确认系统
版本支持该入口。

**信任证书**：首次启动被拦截后，进入设置 → 通用 → VPN 与设备管理 → 在“开发者
App”下选择对应 Apple ID/开发者证书 → 信任。随后重新启动游戏。

**iOS 18.7.12 不支持 TrollStore**：不要尝试 TrollStore 或依赖永久签名的方案；
该版本请使用 Sideloadly/开发者证书流程。也不要为了安装而关闭系统安全机制。

## 7. 存档、升级与备份

- 游戏存档位于 App 的 `user://Save`；预设已开启 Files App/iTunes 文件共享，
  可在 Files 的“我的 iPhone/iPad”中查看并复制 `Save/` 做备份。
- 标题画面的存档页提供“导入”“导出”按钮。Android 调用系统文档选择器；
  iOS 通过 `ios-shell` 的 UIKit 桥接（`WolfIosFilePicker.mm`）打开系统 Files 面板：
  - 导入：点“导入”后直接在 Files 中选择 `.zip` 或 `.sav`。单个 `.sav`
    会先要求选择系统存档或槽 1–4，再弹覆盖确认；ZIP 会说明将替换/移除
    哪些存档并提示自动备份；
  - 导出：游戏先生成 ZIP，再打开系统“存储到文件”面板，可选择 iCloud
    Drive 或“我的 iPhone/iPad”中的目标位置。
- iOS 标题菜单不提供“退出游戏”。该行会让桌面版请求结束进程，而 iOS
  禁止应用自行退出；iOS 端启动时会从菜单和图片层同时移除它。
- 覆盖安装时保持相同 Bundle ID (`com.inusuku.imoutolife`) 和同一 Apple ID，通常可
  保留沙盒数据；升级前仍应先复制 `Save/`。
- 7 天签名过期后不要先删除 App；直接重新签名覆盖安装通常能保留数据。若必须卸载，
  先备份 `Save/`。
- 不要把自己的存档、完整 `Data/` 或注入 IPA 上传到公开仓库、网盘公开链接或 issue。

## 8. 常见问题

| 现象 | 处理 |
| --- | --- |
| `tools/package-shell-ios.sh` 报错非 macOS 环境 | 手动运行本地兜底脚本时才需要 macOS；默认请用 `tools/package_tui.py --profile ios`（GitHub Actions 构建 + 本地注入）。 |
| 未找到 GitHub 凭据 / `HTTP 401` | 设置具 Actions 写权限的 `GITHUB_TOKEN` 或 `GH_TOKEN`，或运行 `gh auth login`、配置 Git Credential Manager，或将 token 写入已被 gitignore 的 `work/out/github_token.txt`（helper 只显示来源，不打印值）。 |
| 触发 workflow 返回 `HTTP 403` / `HTTP 404` | 检查凭据是否有 Actions 写权限与目标仓库可见性；classic PAT 需 `repo` + `workflow`，fine-grained PAT 需 Actions read/write 与 Contents read。 |
| 触发时提示 `Unexpected inputs provided` | `--ios-ref` 指向的分支/标签还没有支持 `version`/`request_id` 的 `ios-shell-unsigned.yml`；改用已更新分支（如 `master`）或省略 `--ios-ref`。 |
| 等待超时 / 需要继续上一次构建 | Actions 运行不会因本地中断而取消；日志会打印 run id，用 `tools/package_tui.py --profile ios --ios-run-id <id> --yes` 继续等待并下载。 |
| 未找到 `ImoutoLife-<version>-shell-ios-arm64-unsigned` artifact | artifact 保留 14 天且 run 必须成功；确认版本号一致后重新触发，或检查 run 日志中的失败步骤。 |
| `libwolf_shell.a` 缺失 | 先在 macOS 执行 `bash tools/build-shell-ios.sh --profile release-dist`，或去掉 `--skip-build`。 |
| `Python 3 was not found` | 安装 Python 3.9+，或设置 `PYTHON_BIN` 指向 `python.exe`。 |
| 注入后提示 `missing Payload/*.app` | 输入不是有效 IPA，或下载/解压不完整；重新获取 engine-only IPA。 |
| App 启动即退出或提示未信任 | 开启开发者模式并信任证书；确认使用的是注入后、由 Sideloadly 重新签名的 IPA。 |
| 7 天后无法启动 | 免费签名过期；用同一账号重新签名覆盖安装，先备份 `Save/`。 |
| 设备/App 数量达到上限 | 在 Apple ID 的开发者设备列表中移除不再使用的设备，或等待配额恢复。 |

## 9. 校验

macOS：

```bash
cd work/out/dist/shell-ios/0.1.5
shasum -a 256 -c SHA256SUMS.txt
```

Windows 可对注入后的 IPA 计算并比对 SHA-256：

```powershell
certutil -hashfile "work\out\dist\shell-ios\0.1.5\ImoutoLife-0.1.5-shell-ios-arm64-full.ipa" SHA256
```

发布检查只需确认最终 IPA 文件名、SHA-256、注入后的 `Payload/*.app/Data/BasicData` 存在且通过 `tools/release_audit.py`；不要把 `work/out/`、IPA 或数据加入 git。

## 10. 历史构建记录（Godot 时期 0.1.1，2026-11-21）

GitHub Actions `iOS Unsigned IPA` run `44794833504`（提交 `fab1413`）已成功完成：

| 产物 | 大小 | SHA-256 |
| --- | ---: | --- |
| `ImoutoLife-0.1.1-ios-arm64-unsigned-engine.ipa` | 32,405,233 B | `17224984a19e29ea82822a0fe2d5ba00e55eec90e2b08b25de1ac9086fec29ff` |
| `ImoutoLife-0.1.1-ios-arm64-unsigned.ipa` | 153,404,823 B | `c742d0f4dfff48eda40ed749859e1b67bb66eeb32685e14706a89cf483e12ff6` |
| `ImoutoLife-0.1.1-ios-arm64-unsigned-slim.ipa` | 125,346,535 B | `f44487f7af9ad4f127e9397570e3e8443c0238c7d0298dbae0d6e354a995759e` |

三个文件位于 `work/out/dist/ios/0.1.1/`，同目录 `SHA256SUMS.txt` 覆盖全部。
两个 full IPA 均包含 `Payload/ImoutoLife.app/Data/BasicData` 与
`Data/NotoSansCJKsc-Bold.otf`，分别对应标准/slim 媒体包。应用显示名为
“妹！生活 ～单色～”，图标来自 `icon_android.png`；导入/导出通过
`wolf-gdext` 的 UIKit 桥接直接打开 iOS「文件」App。iOS 标题菜单只剩
“开始游戏/读取存档”，不再出现会卡住应用的退出项。两个 full IPA 已上传
GitHub Release `v0.1.1`，Release 聚合 `SHA256SUMS.txt` 覆盖全部八个平台包。

本轮 IPA 尚未由 Sideloadly 重新签名安装到 iPhone XR；重新签名安装后即可
验证标题菜单与系统 Files 面板。

## 11. 0.1.2 构建产物（2026-11-23，未上传）

GitHub Actions `iOS Unsigned IPA` run `45043781849`（提交 `3ff1fe9`）成功产出
engine-only IPA；随后在 Windows 侧注入标准/slim Data 与
`NotoSansCJKsc-Bold.otf`：

| 产物 | 大小 | SHA-256 |
| --- | ---: | --- |
| `ImoutoLife-0.1.2-ios-arm64-unsigned-engine.ipa` | 32,423,667 B | `63ab2e9d9bae9510382af0e125a07d5d91b013df534437c992df17966b78db61` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned.ipa` | 153,423,257 B | `49301e25d163934226c32c4cf6c153a05d839399b4c275b80b1f2465f0aad2cc` |
| `ImoutoLife-0.1.2-ios-arm64-unsigned-slim.ipa` | 125,364,969 B | `7a0cf503c2d2510b7e4bbdc130d5bcf0d346b36c45df6b38b35f3b0115d98ff4` |

三个文件位于 `work/out/dist/ios/0.1.2/`，同目录 `SHA256SUMS.txt` 覆盖全部。
`Info.plist` 已核对为 `CFBundleShortVersionString=0.1.2`、
`CFBundleVersion=3`、Bundle ID `com.inusuku.imoutolife`、最低系统版本
`15.0`。两个 full IPA 均包含 `Payload/ImoutoLife.app/Data/BasicData`、
干净 `Data/Save/System.sav`、`Data/NotoSansCJKsc-Bold.otf` 和对应媒体包；
标准/slim 的 `media.pak` 哈希分别与 Windows 标准/slim 成品一致。

按用户要求，本轮**没有上传 `v0.1.2` 的任何 IPA，也没有创建 GitHub Release
或 tag**。正式分发前仍需由 Sideloadly/开发者证书重新签名，并在真机验证
标题页、系统 Files 导入/导出与存档保留。

## 12. 0.1.3 build 5 构建产物（2026-11-30，未上传）

GitHub Actions `iOS Unsigned IPA` run `46439058346`（提交 `61049a5`）在
macOS 上重建 aggressive 定制模板与 GDExtension。此前 run `46434080076`
的日志显示 `GameView.gd` 因 `WolfGame` 静态类型在编辑器导出阶段无法解析；
现已改为 `ClassDB.instantiate("WolfGame")`，第二次日志无 GDScript 解析错误。

| 产物 | 大小 | SHA-256 |
| --- | ---: | --- |
| `ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa` | 26,559,925 B | `3a6962068089b0457ab583aa649e00bd2297da4d2c23ec66050726a03085c27e` |
| `ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 130,474,407 B | `24701eaffc4aaa604e19e85d37547ec409805fd9e2ae596b0991b31dd7955df4` |

新 `ios.zip` SHA-256 为
`2e1d91f6dc50820a5ab5c71de3f644d592fe1cebcfb84446a791d59b52b9ba3d`。
full IPA 的 `Info.plist` 为 0.1.3 / build 5，Bundle ID
`com.inusuku.imoutolife`，最低 iOS 15.0；`Data/Save` 仅 `System.sav`，
media 哈希与 Windows/Android 一致。两个 IPA 的 `SHA256SUMS.txt` 均通过
`sha256sum -c`，尚未做真机或模拟器启动验收。

本轮没有创建或推送 `v0.1.3` tag，没有创建/编辑 GitHub Release，也没有
上传任何发布资产。

## 13. 0.1.3 build 6 构建产物（2026-12-01，未上传）

本节取代 §12 作为当前 iOS 0.1.3 本地验收基线。GitHub Actions
`iOS Unsigned IPA` run `46681273441`（提交 `8f162ec`）在 macOS 上
成功完成 aggressive 定制模板、GDExtension、Godot 导出与无签名
`xcodebuild`，并包含移除固定 stretch/orientation 覆盖的屏幕方向配置。
新模板 `ios.zip` 为 245,850,781 B / SHA-256
`a50a094d4a039657ca793419ab8081b44f02336f22517eaeb765366a1b1267ea`；
artifact ZIP 的 SHA-256 为
`6f7d4bc43d58f0423924c6140662a858be7a4c466c47a7c3cdfc025cbb328b58`。

| 产物 | 大小 | SHA-256 |
| --- | ---: | --- |
| `ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa` | 26,556,707 B | `64171c9e7ed0d1b38028f2c8fb0d84362f6f7108c551a540754d979dfebd239b` |
| `ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 129,732,647 B | `36200dbe40c7a0221ce42e2316eb711a28f4c492570a0e415d66675990303a82` |

engine-only artifact ZIP 的 SHA-256 为
`9a2e7a29762fc46f71f7f4270f68a70b2907f361049113af459d667ca9338d60`。
本地注入使用 Windows 标准包的同一份 `standard-delta` Data 与
`NotoSansCJKsc-Bold.otf`；clean-data 二次检查为 `already_clean=7`、
修复数 0。

验证：

- `Info.plist` 为 `CFBundleShortVersionString=0.1.3`、
  `CFBundleVersion=6`，Bundle ID `com.inusuku.imoutolife`，最低
  iOS 15.0；
- `Data/Save` 仅 `System.sav`，Noto 字体存在；
- `Data/media.pak` 为 82,949,312 B / SHA-256
  `8761e6059ba25e1119386913e829829b7a518b8e268d9cc9d89ede4cd8587e57`；
- 主可执行文件为 arm64 Mach-O、权限 `0755`；IPA 38 个 ZIP entry，
  CRC 通过；
- 两个 IPA 的 `SHA256SUMS.txt` 均通过 SHA-256 复核；TUI
  `--profile verify` 为 `failed=0`。

本轮仅下载 Actions artifact 并在本地注入，未创建或推送 `v0.1.3`
tag，未创建/编辑 GitHub Release，未上传任何发布资产。IPA 仍为无签名
包，需要用户自行重签后真机验证。

## 14. 0.1.3 build 7 与横屏传感器配置（2026-12-02，pre-release 已发布）

本节取代 §13 作为当前 iOS 0.1.3 本地验收基线。GitHub Actions
`iOS Unsigned IPA` run `46850229447`（提交 `d122fb5`）完成 aggressive
定制模板、GDExtension、Godot 导出与无签名 `xcodebuild`。

| 产物 | 大小 | SHA-256 |
| --- | ---: | --- |
| `ios.zip` | 245,850,988 B | `12f993260944174118e49cd3866429ac73b8e2dc684392b508ddbc68ed47b8b6` |
| template artifact ZIP | 241,947,258 B | `0e439a79e2657cbcca7a1def735b14d58f2d021049657cd757bc2d46bf95dfa1` |
| `ImoutoLife-0.1.3-ios-arm64-unsigned-engine.ipa`（仅本地/CI artifact） | 26,556,844 B | `255784d6d6ea178f356f0261ddf1e2827804b68e8c4672298b74e176a9068116` |
| engine artifact ZIP | 26,470,781 B | `babc60110e68a63483899e57e2b1cbe7f6c118d721d41a75334ce723a7151947` |
| `ImoutoLife-0.1.3-ios-arm64-unsigned.ipa` | 129,732,784 B | `5f5867dfbbd2dd877be4438d2ffa3e6f3976b95d289437ccf8d8e49be1bb2d6c` |

`Info.plist` 为 0.1.3 / build 7，Bundle ID
`com.inusuku.imoutolife`，最低 iOS 15.0；iPhone 与 iPad 的方向列表均为
`UIInterfaceOrientationLandscapeLeft` +
`UIInterfaceOrientationLandscapeRight`，不含 portrait。注入使用 Windows
标准包同一份 `standard-delta` Data 与 `NotoSansCJKsc-Bold.otf`；
`Data/media.pak` 为 82,949,312 B / `8761e605...`，`Data/Save` 仅
`System.sav`，主可执行文件为 arm64、权限 `0755`，IPA CRC 与两行
`SHA256SUMS.txt` 通过。

工作流已改为按 `tools/build-godot-template.sh` 的 SHA-256 使用
Actions cache 复用 `ios.zip`；缓存未命中时先校验并复用上一轮成功
artifact，再写入缓存。仅因 workflow 文件变更触发的自动构建已移除。
本轮 run 发生在该改动之前，因此仍执行了一次全量模板构建。

full IPA 已随 GitHub pre-release `v0.1.3`（Release ID `466378645`，
tag `c6335b8`）上传，远端 SHA-256 与本地一致。engine-only IPA 已从
Release 撤下，后续仅作为本地/CI 注入中间产物，不再上传为发布资产。
IPA 仍为无签名包，需要用户自行重签后真机验证左右横屏旋转与触控命中。

## 15. 0.1.4 build 8 构建与发布产物（2026-12-13，已随 v0.1.4 发布）

本节取代 §14 作为当前 iOS 正式发布基线（历史 `0.1.1`/`0.1.2` 的 `-slim` 变体已全面退役，三端统一使用 `standard-lossless` `WOLFDLT1` v2 媒体包）。GitHub Actions `iOS Unsigned IPA` run `49086734592`（提交 `0492ede`，命中定制 iOS 模板缓存）在 `macos-latest` 上完成 GDExtension 静态库、Godot 导出与无签名 `xcodebuild`，随后在本地注入 `0.1.4` Data 与 `NotoSansCJKsc-Bold.otf`：

| 产物 | 大小 | SHA-256 |
| --- | ---: | --- |
| `ImoutoLife-0.1.4-ios-arm64-unsigned`（仅内部 CI artifact） | 26,559,461 B（ZIP） | `93ebf917…` |
| `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（engine-only，仅本地注入输入） | 26,647,365 B | `869b7920d2b8bf54e7970da74d4af4de88725d78b38704dde1bcb1b9b6e1dff9` |
| `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（full Data 注入版，已发布） | 116,761,513 B | `2d25985a87adcb1989e8f0b4e235e2c31290b9cc04edd6fac674f263664af395` |

- `Info.plist` 为 `CFBundleShortVersionString=0.1.4`、`CFBundleVersion=8`，Bundle ID `com.inusuku.imoutolife`，最低 iOS 15.0；iPhone/iPad 仅左右横屏（`window/handheld/orientation=4`）。
- 含 `Data/BasicData/`（9 文件）、`Data/MapData/`（5 图）、干净 `Data/Save/System.sav`、`Data/media.pak`（69,887,520 B）与 `Data/NotoSansCJKsc-Bold.otf`（17,002,248 B）；38 个 ZIP 条目 CRC 全通过，`Payload/ImoutoLife.app/ImoutoLife` 权限 `0755`，`release_audit.py --platform ios` 通过（`RELEASE_AUDIT_OK files=2 bytes=116761619 archives=1 hashed=1`）。
- 完整注入版 `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa` 已随 GitHub Release `v0.1.4`（annotated tag `v0.1.4` → `9486630`，Release ID `480244829`，Latest）发布，engine-only IPA 未上传到任何 Release。
- 后续工作流修复（`ios-unsigned.yml` `actions/checkout@v4` 启用 `fetch-depth: 0`、iOS 导出预设 `[preset.2]` 排除 `icon_windows.png,window_icon.ico`）已于 `da945228` 审计整改 W5 合入 `master`。

## 16. 0.1.5 engine-only IPA 构建（2026-12-20，未发布）

本节记录 0.1.5 预发布线的 iOS 构建，**取代 §15 作为当前最新构建记录**，但**不改变发布口径**：
§15 的 `v0.1.4` full IPA 仍是唯一已发布的 iOS 资产。

**定制模板重建（`4.7.2-aggressive`）**

| 项 | 旧 | 新 | 变化 |
|---|---:|---:|---:|
| `ios.zip`（CI run #18 `50586839072`，模板哈希 `af388a94f2f9a257`） | 245,850,610 B | 226,600,724 B | -19.2 MB / -7.8% |

模板产物已校验落盘到 `work/out/godot-template/out/4.7.2-aggressive/ios/`
（`sha256=8bc658ff…`），并同步 `ios.template.json`；新模板内的 `libgodot.a`
原始 176,961,840 B / 压缩 70,748,264 B，ZIP 76 条目校验通过。

**engine-only IPA（构建中间产物）**

| 项 | 值 |
|---|---|
| 文件 | `work/out/ios-actions/ImoutoLife-0.1.5-ios-arm64-unsigned-engine.ipa` |
| 大小 | **20,873,770 B**（较 0.1.4 的 26,647,365 B 减 5.8 MB / -21.7%） |
| SHA-256 | `29549f01…` |
| 来源 | Actions run **#19** `50591517847`，命中模板缓存 `af388a94f2f9a257`，8m12s 全绿 |
| 前置修复 | `3590f72`：`tools/package-ios.sh:630-643` 无 `--data-dir` 的 engine-only 审计改用 `--platform generic`，带 `--data-dir` 仍用 `--platform ios`（回归 `tools/package` 67/67） |

`tools/build-godot-template.sh` 暂未改 `GRADLE_USER_HOME` 覆写，避免模板哈希失效触发重编。

**full IPA（本地重建，未发布）**

| 项 | 值 |
|---|---|
| 文件 | `work/out/dist/ios/0.1.5/ImoutoLife-0.1.5-ios-arm64-unsigned.ipa` |
| 大小 | 110,987,807 B |
| SHA-256 | `204f0706…` |
| 重建原因 | `efcea25`：`tools/inject-ios-data.sh` 与 `tools/package-ios.sh --data-dir` 先调用 `tools/package/release_data.py stage-ios`，按 `release-data.manifest` 只复制发行明文文件，并用 `work/out/retail_saves/System.sav` 覆盖本地 `System.sav`；本地 `SaveData*.sav` 不再阻断打包，也不会进入 IPA |

**发布规则（重申）**

- **engine-only IPA 只作本地/CI 注入输入**，仅保留在 `work/out/ios-actions/`；
  **禁止**上传 GitHub Release 或任何面向用户的发布资产，Actions 内部 artifact 同理。
- 对外**只发 full IPA**（已注入 Data），且需先通过 `release_audit.py --platform ios`。
- 未经用户当轮明示授权，不得创建/推送 `v*` tag、创建或编辑 GitHub Release、上传任何资产。
- 0.1.5 线**未创建 tag / Release**；iOS 仍为无签名 IPA，需用户自行重签后做真机/模拟器
  启动与 180 帧验收（本轮未执行）。
