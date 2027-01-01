# M11：纯 Rust + Metal iOS 启壳（基于 `5d7613be`，未发版）

- 工单：`docs/plans/work_order_5d7613be_ios_rust_metal_shell.md`（基线提交 `5d7613be26dbbf783debad31ead82750fd713708`，本地工作区文档不入库）。
- 目标形态：纯 Rust `wolf-shell`（`staticlib`）+ `wgpu 30.0.1` Metal 后端 + 极薄 `platforms/ios/` XcodeGen 宿主（iOS 15.0+、`arm64`、`com.inusuku.imoutolife`）。
- 红线保持：六项核心引擎契约（`mouse_consumed_bits`、`CE279 v90`、`Opcode 122 0xFF00`、`CP932 veto`、Balloon `19500..=19503` / `TextQuadKey`、移动端横屏锁定）零改动，`wolf-game`/`wolf-vm`/`wolf-save`/`wolf-format` 代码零改动；`wolf-render` 保持 `#![forbid(unsafe_code)]`（零 `unsafe`），`wolf-shell` 保持 `#![deny(unsafe_code)]`（FFI 全部在 `#[cfg(target_os = "ios")]` 或 `#[cfg(any(target_os = "macos", target_os = "ios"))]` 子模块内局部 `#[allow(unsafe_code)]`）；零新增外部 crate、不升级依赖（`Cargo.lock` 未变）；iOS 默认 60 FPS、ProMotion 仅 `60 / 80 / 120`（永不 90），`high_precision` 恒 `false`（禁 `spin_until`）；数据目录 `Payload/*.app/Data/`（不改 `game_data/`）；CI 仅产不含版权数据的 engine-only unsigned IPA，不打 `v*` tag、不发 Release、不改 `ImoutoBench`，`work/Data/Save/` 仅零售 `System.sav`（`aaf62fc5…`）。
- 并行拆分与写作用域：四个互不重叠写域并行推进（`wolf-render`、iOS 宿主/CI/打包 Python、`font_loader`+`perf_stats`、Lead 的 `wolf-shell` 核心跨端层），Lead 统一验收、E2E 复核、文档与提交。

## 1. Phase 1：`wolf-render` Metal 生命周期与表面契约（WO-IOS-01）

- `crates/wolf-render/src/renderer.rs` 新增：
  - `pub fn wait_idle(&self)`：调用 `let _ = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(2)) });` 在挂起前排空在途 GPU 命令；幂等、可重复调用。
  - `pub fn reconfigure_surface(&mut self)`：返回前台后基于当前 `size` 重查 `surface.get_capabilities(&self.adapter)`，用 `reconcile_surface_config` 调和 format/alpha_mode/present_mode/尺寸（回退 `build_surface_configuration`）后 `surface.configure`，并按需 `sync_swapchain_format` 或 `ui_text.set_screen_size`；设备丢失/零尺寸/无 surface（offscreen）时安全 no-op。
- 核验并以纯函数单测锁定：`select_surface_format` 对 `[Bgra8Unorm, Bgra8UnormSrgb]`（及反序）优先非 sRGB `Bgra8Unorm`；`resolve_frame_latency(None) == 2`（iOS 默认 `desired_maximum_frame_latency = 2`，`WOLF_FRAME_LATENCY` 覆盖保留）；`present_mode` 默认 `AutoVsync`；`default_backend_order` 在 macOS/iOS 为 `[METAL]`，显式 `WOLF_RENDER_BACKEND=metal` 走 `Backends::METAL` 严格单候选（未编译 Metal 的平台返回 `BackendNotCompiled` 不混跑）。
- 测试：
  - 新增 `crates/wolf-render/tests/metal_contract.rs`（5 项）：Metal env override 契约、`wait_idle`/`reconfigure_surface` 离屏与重复安全、4 个 WGSL（`blit`/`eyecare`/`sdf`/`sprite`）离屏像素校验、Pass 2.5 `glyphon` 高清文本在 `wait_idle`/`reconfigure_surface` 前后像素断言、混合模式不回归。
  - `hidpi_game_text.rs` 与 `paged_and_sdf.rs` 的字体候选补 macOS `PingFang.ttc` 等路径，确保 macOS CI 真实跑像素断言而非因缺字体 skip。
  - 本机（Windows GL 后端，真实 NVIDIA GPU）全部实际渲染通过：`wolf-render` lib 92、`metal_contract` 5、`hidpi_game_text` 3、`offscreen` 7、`paged_and_sdf` 5 全过。

## 2. Phase 2：`wolf-shell` 跨端重构与 iOS 平台桥接（WO-IOS-02 / 03 / 04）

- **crate 与跨端层**：
  - `crates/wolf-shell/Cargo.toml` `crate-type = ["rlib", "cdylib", "staticlib"]`。
  - 新增 `mobile_host.rs`（零 `unsafe`、全平台可单测）：统一 `SafeAreaInsets`、`SafImportResult`/`SafExportResult`、`AndroidAudioState`、`MobileHostBridge`（`pub type AndroidHostBridge = MobileHostBridge`）、`PickerRequestQueue`/`MobilePickerAction` 异步选择器请求队列、`app_suspended`、内存警告标记、`audio_paused`/`audio_ducked`/`becoming_noisy`/`audio_route_needs_restart` 命名访问器、`apply_ios_lifecycle`（0–4）、`notify_audio_interruption`、`notify_audio_route_lost`（立即暂停 + `pending_noisy_notice` + 重建标记）及 iOS picker 单调 `request_id` armed/结果队列与过期淘汰/去重/安全 temp 清理。`android_entry.rs` 重导出兼容符号（`AndroidHostBridge`、`AndroidAudioState`、`host_bridge()` 等）并只留 JNI/`GameActivity`/`AAssetManager` 胶水，既有 Android 单测全过。
  - `app.rs` 新增 `pub const IS_MOBILE: bool = cfg!(any(target_os = "android", target_os = "ios"));`；`sync_audio_lifecycle`/`should_pause_audio`/`maybe_resume_audio_after_noisy_input` 在 `IS_MOBILE` 上统一消费 `mobile_host`。
- **`ios_entry.rs` 与启动路径**：
  - `wolf_shell_ios_main() -> i32` 由 `main.m` 调用，由 `winit` `run_app` 内部拥有 `UIApplicationMain`（`main.m` 绝不调用 `UIApplicationMain`）。
  - `data_root` = `<NSBundle.mainBundle.resourcePath>/Data`（只读直读/mmap `media.pak`，零首次解压拷贝）；`save_dir` = `~/Documents/Save`（启动创建并以 `create_new` 只复制一次初始 `System.sav`，绝不覆盖玩家存档）；`config_dir` = `~/Library/Application Support/ImoutoLife`（`frontend.cfg` 与飞行记录/崩溃日志）；`touch_mode = true`；先设 `apply_ios_target_fps(60)`。
  - `ShellSession` 初始化与 `reload_after_save_transfer` 重建 `Game` 时均强制 `game.set_title_quit_enabled(!cfg!(target_os = "ios"))`：iOS 标题页隐藏「退出游戏」按钮与命中区，读档热重载后也不会复活。
- **后台防杀闭环（`app.rs`）**：
  - iOS `suspended` 与 `mobile_host` 后台信号（`WillResignActive`/`DidEnterBackground`）触发 `rendering_suspended = true`、暂停音频、`on_focus_lost(true)` + `persist_dirty_settings()` 落盘、`renderer.wait_idle()`；保持 window/surface 挂载；`about_to_wait` 轮询完宿主队列后提前 `ControlFlow::Wait` 返回，`RedrawRequested`/`try_recover_device_lost`/`render_tick_frame`/`render_only_frame` 同样门控跳过渲染提交。
  - `resumed` / `DidBecomeActive` 复用窗口执行 `reconfigure_surface()`、`apply_ios_target_fps(last_ios_target_fps())`、`engine.request_stream_rebuild()` + `sync_audio_lifecycle()`，重置帧时间基准后恢复渲染。
  - `memory_warning` 与 `wolf_ios_notify_lifecycle(4)` 双通道触发 `session.trim_memory_caches()` + `renderer.trim_text_atlas()`。
- **窗口方向与防误触**：iOS 窗口创建后通过 `winit::platform::ios::WindowExtIOS` 设置 `ValidOrientations::Landscape`、`set_prefers_status_bar_hidden(true)`、`set_prefers_home_indicator_hidden(true)`、`set_preferred_screen_edges_deferring_system_gestures(ScreenEdge::ALL)`；iOS 创建窗口不再套用桌面 `window_size_for`/全屏/`remember_window` 尺寸链。ObjC `WolfIosHostBridge` 只对 `WinitUIViewController` 类懒加载 `class_replaceMethod` 幂等兜底（不全局 swizzle `UIViewController` 基类，避免波及 `UIDocumentPickerViewController` 等系统弹窗；0.5s 保底定时器在挂钩与窗口就绪后自停、进后台 invalidate，不在 `+load` 触碰 `UIApplication.sharedApplication`）。
- **存档导入导出（WO-IOS-04.1）**：
  - `session.rs` `trigger_save_export` / `trigger_save_import` 改为 `cfg(any(target_os = "android", target_os = "ios"))` 统一走 `mobile_host` 的 `PickerRequestQueue`（`PendingSafAction` 为 `MobilePickerAction` 别名），结果统一交既有 `handle_saf_import_result`/`handle_saf_export_result` 复用 SAF 校验、备份、原子解包、弹窗与 Toast。
  - iOS picker 迁移至 `platforms/ios/Sources/WolfIosFilePicker.mm`，回调改为 `wolf_ios_picker_result`（始终非空 C 字符串），导入用 `initForOpeningContentTypes:@[UTTypeData] asCopy:NO` 避免污染 `Documents/Inbox`，流式复制到 `NSTemporaryDirectory()/ImoutoLife-import-<UUID>-<原名>`（`NSFileCoordinator` + security scope + 后台串行队列 + 64 MiB 上限）；导出先 `stage_export_save_zip` 到 `<config_dir>/saf_export_pending.tmp`，ObjC 再复制到 `NSTemporaryDirectory()/ImoutoLife-export-<UUID>/ImoutoLife-saves.zip` 用 `initForExportingURLs:` 导出并清理 `exportTempDir`；Rust 侧处理 `status=0/1/2`（成功/取消静默/错误 Toast），未知/过期 `request_id` 丢弃并只安全清理匹配 `ImoutoLife-import-` 直接普通文件；启动清扫 >24h 临时残留。
- **iOS 字体与 Apple 内存（WO-IOS-04.2 / 04.3）**：
  - `BUNDLED_FONT_CANDIDATES` 在 `Lolita.ttf` 后插入 `NotoSansCJKsc-Bold.otf`；新增 `IOS_CJK_CANDIDATES`（`LanguageSupport/PingFang.ttc` 优先于 `Core/PingFang.ttc`）与 `discover_ios_cjk_fallback()`：固定路径无命中时在 iOS 经 CoreText `CTFontCreateWithName`（`PingFangSC-Semibold`/`PingFangSC-Regular`）+ `CTFontCopyAttribute(kCTFontURLAttribute)` 解析苹方路径（校验 `/System/Library/Fonts` 前缀、`ttf/ttc/otf` 后缀与 `is_file`，所有 CF 对象严格 `CFRelease`）；接入 `discover_primary_font`、`discover_posix_cjk_font` 与 `session.rs` 懒回退。
  - `perf_stats.rs` `current_process_rss_bytes()` 在 `macos/ios` 通过 `mach_task_self_` + `task_info(TASK_VM_INFO=22)` 读取 `phys_footprint`（XNU `task_vm_info` 布局 `size=376`、`phys_footprint` offset `144`、最小 `count=38` 均由编译期断言锁定）。

## 3. Phase 3：`platforms/ios/` 工程、CI 与发行闭环（WO-IOS-05 / 06）

- `platforms/ios/`：
  - `project.yml`（XcodeGen；`.gitignore` 忽略 `ImoutoLife.xcodeproj/`、`build/`、`DerivedData/`，禁提交 `project.pbxproj`）：target `ImoutoLife`、`com.inusuku.imoutolife`、iOS `15.0`、`ARCHS=arm64`、`INFOPLIST_FILE=Info.plist`、`GENERATE_INFOPLIST_FILE=NO`、ARC + `c++17`，按 `native-static-libs` 链接系统框架（含 `AVFAudio`、`CoreFoundation`）与 `-lc++ -lobjc -liconv`，`-force_load $(WOLF_LIB_DIR)/libwolf_shell.a`（`WOLF_LIB_DIR` 默认 `$(SRCROOT)/../target/aarch64-apple-ios/release-dist`）。
  - `Info.plist` 含 `LSRequiresIPhoneOS=true`、`MinimumOSVersion=15.0`、`CADisableMinimumFrameDurationOnPhone=true`、iPhone/iPad 仅横屏方向数组、`UIStatusBarHidden`/`UIViewControllerBasedStatusBarAppearance=true`、`UIFileSharingEnabled=true`、`LSSupportsOpeningDocumentsInPlace=true`、`UIRequiresFullScreen=true`。
  - `main.m` 薄入口仅调 `wolf_shell_ios_main()`；`WolfIosHostBridge.m` 处理 `idleTimerDisabled=YES`、`.ambient` `AVAudioSession` 配置与激活、来电/Siri 中断通知（结束 `setActive:YES` 并传 `shouldResume`）、`OldDeviceUnavailable` 与媒体服务重置路由丢失、生命周期 0–4 与内存警告转发、物理像素安全区转发（变化过滤 + `safeAreaInsetsDidChange` swizzle + 方向通知/有限期保底定时器，仅定点挂钩 `WinitUIViewController` 不污染基类）；`Assets.xcassets` 含无 alpha 1024×1024 RGB `AppIcon-1024.png`。
- 脚本、CI 与 Python 工具：
  - `tools/build-shell-ios.sh`：执行 `cargo rustc --profile release-dist --target aarch64-apple-ios -p wolf-shell --lib --crate-type staticlib`（限定 `staticlib` 避免连带链接 `cdylib` `libwolf_shell.dylib` 时缺宿主 `wolf_ios_*_picker` 符号）并校验 `libwolf_shell.a` 非空、输出大小与 SHA-256；支持 `--profile`、`--out-dir`、`--check-only`（iOS clippy `-D warnings`）、`--dry-run`（零副作用纯打印，未装 `aarch64-apple-ios` target 时也只打印 `rustup target add` 计划并退出 0）。
  - `tools/package-shell-ios.sh`：跑 `xcodegen generate` 与 `xcodebuild ... -sdk iphoneos CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO`（显式传 `WOLF_LIB_DIR` 与 `LIBRARY_SEARCH_PATHS`），用 Python `zipfile`（`create_system=3` + `external_attr` 保留 Unix 可执行位）产出 `ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa` 与 LF `SHA256SUMS.txt`（双空格格式），拒绝任何 `Data/`/`*.sav` 进包，默认自跑 `release_audit.py --platform ios-shell`；支持 `--app-dir`/`--lib`/`--skip-*`/`--dry-run` 便于离线测试。
  - `.github/workflows/ios-shell-unsigned.yml`：`macos-15`、`workflow_dispatch`（`version`、`request_id`）、仓库固定 action SHA、`actions:read + contents:read`；装 `aarch64-apple-ios` 与 `xcodegen` 后先跑 `WOLF_RENDER_BACKEND=metal cargo test -p wolf-render`，再构建静态库、打包 IPA、跑 `release_audit.py --platform ios-shell`，上传 artifact `ImoutoLife-<version>-shell-ios-arm64-unsigned`（含 IPA 与 `SHA256SUMS.txt`，`if-no-files-found: error`）。既有 `.github/workflows/ios-unsigned.yml` 保留未动。
  - `tools/release_audit.py`：新增 `--platform ios-shell`（校验 IPA 命名、`SHA256SUMS.txt` 覆盖与哈希、单一 `Payload/*.app`、路径安全、零 `SaveData*.sav`/`Data/`/`media.pak` 引擎包泄漏、`plistlib` 解析 `Info.plist` 横屏与 `CADisableMinimumFrameDurationOnPhone is True`、文件共享键与可执行权限位）。
  - `tools/package/ios_actions.py`：新增 `FLAVOR_IOS_SHELL` 与 `--flavor {godot,ios-shell}`（默认 `godot` 完全兼容），`fetch_artifacts`/`fetch` 等支持 `flavor` 参数；`ios-shell` 拉取对应 workflow 与 artifact 并强制校验 `SHA256SUMS.txt` 后解出内层 IPA；新增 `inject_into_ipa` 与 `--inject-data-dir`/`--inject-out`/`--inject-font`/`--force` 直接产出注入后的 IPA。
  - `tools/package_tui.py`：新增 `ios-shell` profile（CLI `--profile ios-shell`、高级菜单键 `8`，既有键位与 `all`/`release` 宏不变），拉取壳 IPA 后接既有 `tools/inject-ios-data.sh` 干净暂存链路产出 `ImoutoLife-<version>-shell-ios-arm64-full.ipa` 与 `SHA256SUMS.txt`（M21 起统一落盘至 `dist/<version>/ios/`），并以 `--platform ios` 校验全量 IPA 含 `Data/`。
- 契约与交接文档：扩展 `docs/IOS_METAL_SHELL.md` §7–§9（`UIApplicationMain` 归属、`+load` 禁触 `sharedApplication`、C ABI 符号表、后台防杀闭环、传档/字体/内存、打包/审计/注入参数）；`AGENTS.md` §5 补 `platforms/ios/` 宿主目录说明。

## 4. 验证结果

### 本机已实跑通过

- **格式与 Clippy**：
  - `cargo fmt --all -- --check` 通过。
  - `cargo clippy --workspace --all-targets -- -D warnings` 通过。
  - `cargo clippy -p wolf-shell --features windows-subsystem --all-targets -- -D warnings` 通过。
  - `cargo clippy -p wolf-shell --lib --target aarch64-apple-ios -- -D warnings` 通过（0 warnings；同时编译期求值 XNU 结构体大小/偏移断言）。
  - `bash tools/build-shell-android.sh --check-only`（`aarch64-linux-android` clippy `-D warnings`）通过（Android 无回退）。
- **交叉编译与静态库符号实证**：
  - `cargo check -p wolf-shell --lib --target aarch64-apple-ios` 通过。
  - 在本机用 NDK `llvm-ar` 实测 `aarch64-apple-ios` + `release-dist`（`strip="symbols"` + fat LTO + `panic="abort"`）`staticlib` 构建，`llvm-nm` 确认 `#[no_mangle]` 导出为全局 `T` 符号（`_wolf_shell_ios_main` 等未被 strip 剥掉），配合 `-force_load` Xcode 链接符号可见。
- **Rust 测试**：
  - 隔离离线（`WOLF_DATA_ROOT=$PWD/work/out/no-data-for-tests`、`WOLF_GAME_DIR=$PWD/work/out/no-such-game`）`cargo test --workspace --no-fail-fast`：**exit 0，passed=2039 / failed=0**（完整日志核对，无 `FAILED`）。其中 `wolf-shell` lib 276 项（含全部既有 `android_entry`/`session` 测试及新增 `mobile_host`/`ios_entry` 测试）、`wolf-render` lib 92 项与全部 GPU 集成测试在本机真实 GPU 上通过。
  - 默认实数据 `cargo test --workspace --no-fail-fast`：exit 101，`passed=2029 / failed=10`；10 项全部在未改动的 `wolf-game`/`wolf-save` 既有套件（8 项干净零售 `System.sav`-only 基线缺 `SaveData01.sav` 前置：`m1_title_load` 1、`m2_daily_loop` 3、`m3_title_mouse` 1、`m3_week_loop` 3；1 项长期记录 `hidden_and_transparent_pictures_do_not_report_hover` 1 vs 0；1 项 Steam 实机存档 `the_tables_hold_the_numbers_the_game_ships` 数值差异），`wolf-shell` 与 `wolf-render` 0 失败。跑后已删除测试生成的 `System.sav.prev`，`work/Data/Save/` 恢复仅零售 `System.sav`（sha256 `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`）。
  - `WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify`：`PASS — 64 check(s) matched baseline, 1 pending`（PASS 64 / 1 SKIP）。
- **Python 与审计**（本机无 `python3` 命令，用 `python` + `PYTHONUTF8=1`）：
  - `python -m unittest discover -s tools -p "test_*.py"`：**86/86 OK**。
  - `python -m unittest discover -s tools/package -p "test_*.py"`：**122/122 OK**。
  - `python tools/release_audit.py --repo-scan`：**`REPO_AUDIT_OK leaks=0`**。
- **离线端到端（无签名 IPA → 注入真实 `media.pak` → TUI 同款审计）**：
  - 合成 `ImoutoLife.app`（真实 `Info.plist` 变量替换、可执行位 `0755`）经 `bash tools/package-shell-ios.sh --app-dir ...` 产出 `ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa` 与 `SHA256SUMS.txt`：`--platform ios-shell` 审计 `RELEASE_AUDIT_OK files=2 bytes=1408 archives=1 hashed=1`，`Payload/ImoutoLife.app/ImoutoLife` mode `0o100755`、`create_system=3`、包内零 `Data/`。
  - 用真实 `media.pak`（69,887,520 B）+ 干净 `Data/`（`BasicData/Game.dat`、零售 `System.sav`）运行 `tools/package/ios_inject_data.py` 注入成功：full IPA 内 `Data/media.pak` 大小一致、`Data/Save/System.sav` 哈希为零售 `aaf62fc5…`、无 `SaveData*.sav`、`ImoutoLife` 可执行位保持 `0o100755`，注入器内置审计 `RELEASE_AUDIT_OK`。
  - 按 `package_tui.run_release_audit_for_profiles` 完全一致参数（`release_audit.py --dist <full.ipa> --platform ios --dist <SHA256SUMS.txt>`）实跑 exit 0：`RELEASE_AUDIT_OK files=2 bytes=69984836 archives=1 hashed=1`。测试临时目录已清理。

### 尚未验证（需 macOS runner / 真机）

- 本机为 Windows（无 macOS/Xcode/Metal SDK），以下留给 `.github/workflows/ios-shell-unsigned.yml` 首次 `workflow_dispatch` 与后续真机：
  1. `macos-15` 上真实 `WOLF_RENDER_BACKEND=metal cargo test -p wolf-render`（Metal GPU 像素断言）与 `cargo build --target aarch64-apple-ios` 链接完整静态库（含 `cdylib`/`staticlib`）。
  2. 真实 `xcodegen generate`、`xcodebuild` 编译 `WolfIosHostBridge.m`/`WolfIosFilePicker.mm` 并链接 `libwolf_shell.a` 产出无签名 IPA，随后本地 `ios_inject_data.py` 注入实机安装。
  3. iPhone 真机清单：首启无二次解压、标题无「退出游戏」、Pass 2.5 与护眼生效；连续 5 次后台/锁屏/前台无 `0xdead10cc` 或 Metal 强杀；`.ambient` 静音键静音、来电/闹钟中断暂停与恢复、拔耳机暂停；刘海/灵动岛安全区避让 QuickDock 与左滑、Home 条防误触；ProMotion 默认 60、快捷设置 `60/80/120`（无 90）；应用内导入/导出 `.zip` 与 `.sav` 与「文件」App `Documents/Save/` 备份闭环。

## 5. 红线核对与空间清理

- 六项引擎契约零改动（`wolf-game`/`wolf-vm` 未改）；`wolf-render` `#![forbid(unsafe_code)]`、`wolf-shell` `#![deny(unsafe_code)]` 保持；未升级依赖或新增 crate（`Cargo.lock` 未变）；未改 `ImoutoBench`；未创建/推送 `v*` tag、未创建/编辑 GitHub Release、未上传任何发布资产；`ios-unsigned.yml` 保留未删。
- 常规清理（`target/debug/incremental`、`target/release`、`target/ver6`、`target/aarch64-apple-ios` 交叉检查缓存、`work/out/saveprobe`、日志/探针与测试 scratch）后 `du -sh .` = **4.8G**（`work` 3.1G、`work/Data` 182M、`work/out` 2.9G、`target` 685M）；`work/Data/Save/` 仅零售 `System.sav`。
