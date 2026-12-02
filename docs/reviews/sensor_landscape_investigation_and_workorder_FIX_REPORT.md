# 横屏传感器调查工单核验与整改报告

**工单基线**：`bee519fe`
**整改提交**：`d122fb5`（`fix(godot): enable sensor landscape on mobile`）
**日期**：2026-12-02

## 1. 核验结论

工单指出的用户体验问题成立，但基线描述已过时。当前 master 在
`8f162ec` 中早已移除固定的 `window/stretch/aspect="keep"` 与
`window/handheld/orientation=0`，因此工单所称“仍锁死单向横屏”的代码行
已不存在。实际缺口是：项目没有显式启用 `SCREEN_SENSOR_LANDSCAPE`，导致
上一轮 APK/IPA 仍按 Godot 默认方向导出。

整改前产物证据：

- Android APK 的 `android:screenOrientation=0`，即单向 `landscape`；
- iOS `Info.plist` 的 iPhone/iPad 方向列表各只有一个横屏方向，
  无法在系统层跟随 180° 翻转。

## 2. 整改内容

| 文件 | 修改 |
|---|---|
| `godot/project.godot:31` | 增加 `window/handheld/orientation=4` |
| `godot/scripts/GameView.gd:687,4038` | `_ready()` 调用 `_apply_mobile_orientation()`；非 headless 移动端设置 `DisplayServer.SCREEN_SENSOR_LANDSCAPE` |
| `tools/package-android.sh:366` | 打包前要求上述配置行逐字存在 |
| `tools/package-ios.sh:260` | 同上 |
| `godot/tests/smoke.gd:69` | 校验 ProjectSettings 中方向值为 `SCREEN_SENSOR_LANDSCAPE` |
| `godot/export_presets.cfg:91,150` | Android `versionCode=8`、iOS build `7` |
| `.github/workflows/ios-unsigned.yml:33,40,49,154` | 按模板脚本 SHA-256 缓存 aggressive iOS 模板；缓存未命中时复用上一轮成功 artifact；移除 workflow 文件变更触发的自动重建 |

## 3. 方向枚举说明

工单建议在 `aapt2` 中核验 `screenOrientation=6`，但 Godot 4.7 的实际映射是：

```text
DisplayServer.SCREEN_SENSOR_LANDSCAPE
    -> ActivityInfo.SCREEN_ORIENTATION_USER_LANDSCAPE (11)
```

该映射同时存在于 Android 导出器和运行时
`platform/android/java/.../GodotIO.java`，因此新 APK 的
`screenOrientation=11` 是预期值，不是回退成单向横屏。`userLandscape`
在系统自动旋转开启时支持左右横屏；旧产物的 `0` 才是固定单向。

## 4. 验证结果

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets
  -- -D warnings`、`git diff --check`、`bash -n tools/*.sh`、
  `python -m compileall -q tools` 通过。
- `bash tools/smoke-godot.sh` 通过，首行输出
  `smoke: handheld_orientation=sensor_landscape`，仍为
  `pictures=4 sprites=4`。
- `cargo test -q --workspace --no-fail-fast` 仍有既有的存档/UI 夹具漂移
  target 失败；本轮未修改 Rust 代码，未将其作为发布阻断新增项。
- Windows 成品 `--headless --quit-after 180` 返回 0，日志含
  `Godot Engine v4.7.2.stable.custom_build` 与 `[build v0.1.3]`。
- Android APK：`versionCode=8` / `versionName=0.1.3` / arm64-v8a；
  `screenOrientation=11`；v2/v3 签名、证书
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`、
  zipalign 与 `verify-apk --require-so` 均通过。
- iOS IPA：build 7；iPhone 与 iPad 均同时包含
  `UIInterfaceOrientationLandscapeLeft` /
  `UIInterfaceOrientationLandscapeRight`，无 portrait；
  `Data/Save` 仅 `System.sav`，主可执行文件为 arm64、权限 `0755`。
- 三端 `Data/media.pak` 均为 82,949,312 B /
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`。

## 5. 三端产物

| 文件 | 字节数 | SHA-256 |
|---|---:|---|
| Windows 便携 ZIP | 111,513,534 | `a0b64eaa19f0537da17d4680eaf7d7f0bb0850d75a3c2cb1fdf2c17a79642409` |
| Windows NSIS | 104,319,622 | `b1ec92fa9b222331e99970ed9e4aa31c9d4584946cce0f5d5a036940d2ba397f` |
| Android APK | 107,981,129 | `46890eddfe4a219c12e93853e539dee56944d69e98ea1ecceab67c084d153d5c` |
| iOS engine-only IPA（仅本地） | 26,556,844 | `255784d6d6ea178f356f0261ddf1e2827804b68e8c4672298b74e176a9068116` |
| iOS full IPA | 129,732,784 | `5f5867dfbbd2dd877be4438d2ffa3e6f3976b95d289437ccf8d8e49be1bb2d6c` |

三端均使用 aggressive 定制模板；Windows/Android 在本地生成，iOS 在
GitHub Actions run `46850229447` 生成。iOS 模板 `ios.zip` 为
245,850,988 B / `12f993260944174118e49cd3866429ac73b8e2dc684392b508ddbc68ed47b8b6`。
TUI `--profile verify` 为 `checked=22 missing=14 failed=0 hashed=29`，
未构建项仅为 CLI/playable/slim 通道。

## 6. 剩余验收项

需要在真机上确认：左横屏启动正常；旋转 180° 后画面跟随翻转；旋转后
标题菜单、主界面按钮与存档槽的触控命中与画面一致。系统“方向锁定”需关闭，
否则 Android 的 `userLandscape` 会遵循用户锁定。

已发布 GitHub pre-release `v0.1.3`（Release ID `466378645`，tag
`c6335b8`，5 个资产）；engine-only IPA 已撤下且后续不再作为发布资产。
远端大小与 SHA-256 已逐项复核，公共 `SHA256SUMS.txt` 与本地一致。
`v0.1.2` 仍为 latest 正式版。
