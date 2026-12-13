# M9 — 0.1.4 三端打包与空间清理

- **完成日期**：2026-12-13（基于 `0492ede` 全平台适配 T1–T7 + P3 微调重打；初版构建于 2026-12-11）
- **基线提交**：`9486630`（运行二进制基于 `0492ede`，含 `ae2a063` 全平台适配 P0/P1/P2 T1–T7、`0492ede` 淡出切后台/script `.uid` 微调与 `9486630` `choice.rs` `cargo fmt` 修复；GitHub Actions CI run `49090063817` 全绿）
- **规格来源**：`docs/release/PACKAGING.md`、`docs/release/PACKAGE_TUI.md`
- **发布状态**：**已正式发布**（annotated tag `v0.1.4` 指向 `9486630`，GitHub Release `480244829`，仅包含 Windows Setup/ZIP、Android 正式签名 APK、iOS 完整注入 IPA 与 `SHA256SUMS.txt`）

## 1. 版本提升

版本统一提升到 `0.1.4`，四处同步：

| 位置 | 字段 | 值 |
| :--- | :--- | :--- |
| `Cargo.toml` | `[workspace.package].version` | `0.1.4`（`Cargo.lock` 同步 9 个 crate） |
| `godot/export_presets.cfg` | `application/file_version` / `product_version` | `0.1.4.0` |
| `godot/export_presets.cfg` | Android `version/code` / `version/name` | `9` / `0.1.4` |
| `godot/export_presets.cfg` | iOS `short_version` / `version` | `0.1.4` / `8` |
| `godot/scripts/GameView.gd` | `APP_VERSION_FALLBACK` | `0.1.4` |

`bash tools/smoke-godot.sh` 的版本一致性闸门通过（`smoke: app_version_fallback=0.1.4`）。

## 2. 产物

### 2.1 Windows（Godot 4.7.2 aggressive 定制模板 + standard-lossless）

| 文件 | 字节 | SHA-256 |
| :--- | ---: | :--- |
| `work/out/dist/godot/0.1.4/Imouto Life.exe` | 52,584,520 | 见 `checksums.txt` |
| `work/out/dist/godot/0.1.4/bin/wolf_gdext.dll` | 2,471,936 | 同上 |
| `work/out/dist/godot/0.1.4/Data/media.pak` | 69,887,520 | 同上 |
| `ImoutoLife-0.1.4-windows-amd64.zip` | 98,549,673 | `a1145b2c6e387b716ef5bed7ceff57c5e8028aa42429e11206697e050193c2b2` |
| `ImoutoLife-0.1.4-windows-amd64-setup.exe` | 91,193,509 | `48a676a03d923123d1c12650f33e303f84c5162b35122acb97e05a754cf014d3` |

包目录 22 文件 / 140,031,317 B，`release_audit` 载荷审计 OK（`windows` 与 `windows-archive` 均通过）。打包后的 `Imouto Life.exe`
headless `--quit-after 180` 退出码 0，日志含 `v4.7.2.stable.custom_build` 与 `[build v0.1.4]`。

### 2.2 Android（arm64-v8a，正式 release 证书）

| 文件 | 字节 | SHA-256 |
| :--- | ---: | :--- |
| `ImoutoLife-0.1.4-android-arm64.apk` | 95,043,574 | `0efee425fc894f051511e1cb3a50edac3eb7f4e0ff3ee6c5d2cc57fbf32521e6` |

- 签名证书 SHA-256 `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`，
  与 0.1.3 正式包**同一证书**，可直接覆盖升级。
- `versionCode=9` / `versionName=0.1.4`，minSdk 24 / targetSdk 36，`libwolf_gdext.so` 2,293,752 B。
- `verify-apk --require-so` 通过：zip 条目 144、assets 56、arm64 `.so` 存在、清单 15 文件；`release_audit` OK（`files=5 bytes=95806605`）。
- 证书与口令位于 gitignore 的 `work/out/android/private/`。

### 2.3 iOS（GitHub Actions 出引擎包 + Windows 注入数据）

iOS 引擎包必须由 macOS + Xcode 产出，仓库用 `.github/workflows/ios-unsigned.yml`
（`workflow_dispatch`）在 macOS runner 上完成定制模板、GDExtension 静态库与无签名
`xcodebuild`。本轮流程：

1. 推送 `0492ede` 后用仓库 git 凭据派发工作流，run `49086734592`
   （`iOS Unsigned IPA`，macos-latest，命中定制 iOS 模板缓存）→ 成功，产出两个**内部 workflow artifact**：
   `ImoutoLife-0.1.4-ios-arm64-unsigned`（`16664768527`，26,559,461 B，SHA-256 `93ebf917…`）与
   `ImoutoLife-0.1.4-ios-custom-template`。按仓库规则，engine-only artifact 只作
   构建注入用途，**未挂到任何 Release**。
2. 下载 engine-only IPA
   `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（26,647,365 B，SHA-256
   `869b7920d2b8bf54e7970da74d4af4de88725d78b38704dde1bcb1b9b6e1dff9`），
   `Info.plist` 为 `0.1.4` / build `8`，iPhone 与 iPad 均为左右横屏，
   `Payload/ImoutoLife.app/ImoutoLife` 保持 `0755`，内含 11,703,512 B 的
   `ImoutoLife.pck`（含 `0492ede` 的全部 GDScript 与 Rust GDExtension）。
3. 在 Windows 本地注入数据：

```bash
bash tools/inject-ios-data.sh \
  work/out/ios-actions/ImoutoLife-0.1.4-ios-arm64-unsigned.ipa \
  work/out/dist/godot/0.1.4/Data \
  --font work/out/ios-fonts/NotoSansCJKsc-Bold.otf \
  --out work/out/dist/ios/0.1.4/ImoutoLife-0.1.4-ios-arm64-unsigned.ipa \
  --force
```

产物校验：

| 项 | 结果 |
| :--- | :--- |
| full IPA | 116,761,513 B，SHA-256 `2d25985a87adcb1989e8f0b4e235e2c31290b9cc04edd6fac674f263664af395` |
| 条目 / CRC | 38 条目，`testzip()` 全通过 |
| `Info.plist` | `CFBundleShortVersionString=0.1.4`、`CFBundleVersion=8` |
| 横屏 | iPhone / iPad 均只有左右横屏，无竖屏 |
| Data | `BasicData/` 9 文件、`MapData/` 5 图、`Save/` 仅 `System.sav`、`media.pak` 69,887,520 B、`NotoSansCJKsc-Bold.otf` 17,002,248 B |
| 权限 | `ImoutoLife` 0755 |
| `release_audit --platform ios` | `RELEASE_AUDIT_OK files=2 bytes=116761619 archives=1 hashed=1` |

engine-only IPA 仅本地保留在 `work/out/ios-actions/`（作后续注入输入），未进
`work/out/dist/`，也不会作为发布资产。

### 2.4 其他

| 包 | 路径 | 大小 |
| :--- | :--- | ---: |
| 诊断 CLI | `work/out/dist/0.1.4/` | 13,342,720 B（`wolf-cli.exe`） |
| 可双击完整包 | `work/out/dist/0.1.4-playable/` + `Imouto Life-0.1.4-playable.zip` | 195 MB / 166,212,527 B |

## 3. 媒体

`media-stage` 重新生成 `WOLFDLT1` v2 staging：733 文件 / 113,002,637 B →
70,907,383 B（-37.25%），full=261 / mode1=287 / mode2=10 / mode3=113，最大深度 3；
`media.pak` 69,887,520 B（66.65 MiB），严格 `T=0` 无损校验通过。三端统一
`standard-lossless` profile。

## 4. 空间清理

删除项：0.1.2 包体、0.1.3 的 Windows/Android/iOS full 包体、`portable/` 打包暂存、
`delta/` 媒体 staging 缓存、`android/media.pak` 打包暂存、文本审计与各类一次性探针
产物、历史 GitHub API 探针输出、2026-11/12-01 的历史打包日志，以及
`target/release`、`target/debug/incremental`、`target/ver6`、`target/test-scratch`。

另删除 0.1.3 的 engine-only IPA、已被 CI 新模板取代的本地 iOS 定制模板（234.5 MiB，Windows 上不可用，CI artifact 保留 14 天）、GitHub API 探针输出与派发用凭据文件。

保留项：`work/Data`（本作数据 183 MB）、`work/out/dist` 下的 0.1.4 产物、
`work/out/android/private/`（发布证书）、`work/out/godot-template/`（定制模板，
含本机不可重建的 iOS 模板）、`work/out/ios-fonts/`、`work/out/tools/`、
`work/out/retail_saves/`、`target/debug`、`target/godot`、`target/release-dist`、
`target/aarch64-linux-android`。

清理后 `du -sh .` = **1.7 GB**（清理前 2.3 GB）：work 1.3 GB（其中 Data 183 MB、
dist 797 MB）、target 390 MB。

## 5. 验证

- `cargo test -q -p wolf-game --lib`：389 passed。
- `cargo fmt --all -- --check`、`cargo clippy -q -p wolf-game -p wolf-gdext --all-targets -- -D warnings`：通过。
- `bash tools/smoke-godot.sh`：exit 0，`pictures=4 sprites=4`，`app_version_fallback=0.1.4`。
- `WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify`：PASS 64 / 1 SKIP。
- 打包后 `Imouto Life.exe` headless 180 帧：exit 0，日志 `[build v0.1.4]`。
- `release_audit`：Windows 载荷与 Android 载荷均 `RELEASE_AUDIT_OK`。
- TUI `verify`：Windows checked=7、CLI checked=3、playable checked=4，missing=0、failed=0。
- iOS full IPA：CRC 全通过、版本 0.1.4/8、横屏、媒体与字体齐备、`release_audit --platform ios` 通过。

## 6. 发布记录

1. `v0.1.4` 已于 2026-12-13 正式发版（tag `v0.1.4` → `9486630`，Release ID `480244829`，设为 Latest）：
   - 上传资产共 5 项：`ImoutoLife-0.1.4-windows-amd64-setup.exe`（91,193,509 B）、`ImoutoLife-0.1.4-windows-amd64.zip`（98,549,673 B）、`ImoutoLife-0.1.4-android-arm64.apk`（95,043,574 B）、`ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（116,761,513 B，完整 Data 注入版）与 `SHA256SUMS.txt`（415 B）。
   - engine-only IPA 未挂到 Release。
2. 同步规范了既有标签（`v0.1.0`–`v0.1.3` 统一为带说明注解标签，保持原提交与日期不变）与既有 GitHub Release（`v0.1.0`、`v0.1.2`、`v0.1.3`）的标题、更新内容、SHA-256 资产表与安装升级说明格式。
