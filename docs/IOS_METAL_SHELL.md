# iOS Metal Shell 高刷与 ProMotion 桥接契约

本文记录后续 `ios-shell` Xcode 宿主工程的显示与帧率桥接约束，对应 `crates/wolf-shell/src/ios_display.rs` 与 `frame_pacing` 的 iOS 接入契约。

## 1. 架构与系统要求

- **宿主形态**：`ios-shell` Xcode 工程使用纯 Rust `wolf-shell` + `wgpu` Metal 后端（非 Godot iOS）。Rust 静态/动态库通过 Xcode 宿主工程链接运行。
- **部署目标**：iOS 15.0+。`CADisplayLink.preferredFrameRateRange` 与 `CAFrameRateRange` 自 iOS 15.0 起提供。
- **桥接实现**：`ios_display.rs` 跨平台纯逻辑无 `unsafe`；仅 `#[cfg(target_os = "ios")] mod imp` 通过系统 libobjc FFI（`objc_getClass` / `sel_registerName` / `objc_allocateClassPair` / `class_addMethod` / `objc_msgSend`）动态创建私有 `NSObject` 子类实例与常驻 `CADisplayLink`，零新增 Cargo crate。宿主按常规 iOS App 链接 UIKit / Foundation / QuartzCore。

## 2. 默认帧率与开放档位

- **默认帧率**：iOS 默认 **60 Hz**（高刷默认关闭，与移动端既定策略一致；`default_target_fps(RefreshPlatform::Ios, &tiers)` 返回 `60`）。
- **硬件上限探测**：`query_ios_max_refresh_hz()` 在 iOS 上读取 `UIScreen.mainScreen.maximumFramesPerSecond`（非正数或非有限值回退 `60.0`），非 iOS 桩返回 `60.0`。
- **档位规则**（由 `available_fps_tiers(RefreshPlatform::Ios, &[max_hz])` 统一计算）：
  - **ProMotion**（`max_hz >= 118.5`，即 `UIScreen.main.maximumFramesPerSecond >= 118.5`）：开放 **`[60, 80, 120]`**。
  - **非 ProMotion**（60 Hz 屏等）：仅开放 **`[60]`**。
  - **绝不开放 90 Hz**：120 Hz ProMotion 面板上 90 Hz 属于非整数分频，会引入 3:2 节奏抖动。`ios_display::clamp_ios_target_fps` 只接受 `{60, 80, 120}`，其余输入一律钳制到最近合法档（平局取较小者），例如 `70→60`、`90→80`、`100→80`、`0→60`、`200→120`，**绝不下发 90**。

## 3. `Info.plist` 必备项与屏幕方向

- 必须声明 `CADisableMinimumFrameDurationOnPhone` 为 `true`：

  ```xml
  <key>CADisableMinimumFrameDurationOnPhone</key><true/>
  ```

  即 `<key>CADisableMinimumFrameDurationOnPhone</key><true/>`（布尔值 `YES` / `true`）。

  缺少该键时，iPhone ProMotion 机型系统会把 `CADisplayLink` 触发间隔和 Metal 层最小呈现间隔限制在 60 Hz，设置 `preferredFrameRateRange` 也无法达到 80/120 Hz。
- **屏幕方向**：保持横屏锁定，与移动端既定约束一致。`UISupportedInterfaceOrientations`（及 `UISupportedInterfaceOrientations~ipad`）仅包含 `UIInterfaceOrientationLandscapeLeft` 和 `UIInterfaceOrientationLandscapeRight`，不包含任何 Portrait 方向。

## 4. 与 `wgpu` Metal `CAMetalLayer` 对齐的控帧方式

- **呈现模式**：`wgpu` Metal Surface 使用 `PresentMode::Fifo` 或 `PresentMode::AutoVsync`（`AutoVsync` 解析为垂直同步的 `Fifo`），由 CoreAnimation / 系统 VSync 对齐帧边界，避免非同步呈现带来的撕裂。
- **帧率区间设置**：调用 `ios_display::apply_ios_target_fps(target_fps)`，内部先钳制到 `{60, 80, 120}`，再对常驻 `CADisplayLink` 设置 `preferredFrameRateRange` 为 `CAFrameRateRange { minimum: fps, maximum: fps, preferred: fps }`（三者相等，锁定目标分频档）。
- **`CADisplayLink` 生命周期**：内部类名带进程 id 的私有 `NSObject` 子类实现 `tick:` 空方法，通过 `displayLinkWithTarget:selector:` 创建并 `addToRunLoop:forMode:` 加入 `[NSRunLoop mainRunLoop]` 的 `NSRunLoopCommonModes`（保证触控追踪模式下仍存活）。实例保存在 `OnceLock` 中，不 `invalidate`，生命周期与进程一致；它承载 ProMotion 帧率提示，渲染帧仍由 `wgpu` Metal 提交链路驱动。
- **线程约束**：`apply_ios_target_fps` 与 `query_ios_max_refresh_hz` 在 iOS 上触达 UIKit / `CADisplayLink`，**必须在主线程（UI 线程）调用**。

## 5. 严禁桌面式忙等自旋（功耗与发热约束）

- **严禁**在 iOS Metal 壳中启用桌面式 `spin_until` / `plan_frame_wake` 忙等自旋：禁止调用 `frame_pacing::spin_until`，`high_precision` 必须为 `false`。
- 调用 `frame_pacing::plan_frame_wake` 时 **`high_precision` 参数在 iOS 必须恒为 `false`**。`high_precision == false` 时 `plan_frame_wake` 只会返回 `RunNow` 或 `WaitUntil(target)`，不会返回 `SpinThenRun`。
- 帧间等待一律交由系统 VSync（`Fifo` / `AutoVsync` 呈现）与 `CADisplayLink` 控帧，禁止 CPU 忙等空转造成耗电与机身发热降频。

## 6. 桥接调用契约与状态重放

标准接入顺序：`query_ios_max_refresh_hz` → `available_fps_tiers(RefreshPlatform::Ios, &[max_hz])` → UI 切换/启动时 `apply_ios_target_fps`。

```text
query_ios_max_refresh_hz() -> f32
  -> available_fps_tiers(RefreshPlatform::Ios, &[max_hz]) -> Vec<u32>
       // 非 ProMotion: [60]；ProMotion: [60, 80, 120]
  -> default_target_fps(RefreshPlatform::Ios, &tiers)  // 默认 60
  -> UI 档位切换 / 启动应用时: apply_ios_target_fps(selected_fps) -> u32
```

- `apply_ios_target_fps` 返回实际生效的钳制后 fps，同时写入原子状态；`last_ios_target_fps()` 可随时读取最近一次生效值（初始 `60`）。
- `CAMetalLayer` 或 `wgpu` Surface 重建后，如需恢复此前帧率提示，调用 `apply_ios_target_fps(last_ios_target_fps())` 重放即可。
- Rust 模块挂载由 `crates/wolf-shell/src/lib.rs` 中的 `pub mod ios_display;` 提供。

### 公开接口签名速查

| 接口 | 签名 | 说明 |
| --- | --- | --- |
| `IOS_SUPPORTED_FPS` | `pub const IOS_SUPPORTED_FPS: [u32; 3] = [60, 80, 120];` | 合法 iOS 帧率档位 |
| `clamp_ios_target_fps` | `pub fn clamp_ios_target_fps(target_fps: u32) -> u32` | 纯函数钳制到 `{60, 80, 120}` |
| `apply_ios_target_fps` | `pub fn apply_ios_target_fps(target_fps: u32) -> u32` | 钳制、记录并在 iOS 下发 `preferredFrameRateRange` |
| `last_ios_target_fps` | `pub fn last_ios_target_fps() -> u32` | 读取最近生效 fps（初始 `60`） |
| `query_ios_max_refresh_hz` | `pub fn query_ios_max_refresh_hz() -> f32` | iOS 读 `UIScreen` 上限；非 iOS 返回 `60.0` |

## 7. 纯 Rust + Metal `ios-shell` 宿主工程契约

宿主位于仓库根目录 `ios-shell/`（XcodeGen 声明 `project.yml`；**禁止提交 `.xcodeproj` / `project.pbxproj`**，`tools/package-shell-ios.sh` 每次构建前执行 `xcodegen generate`）：

- **形态**：薄 ObjC/ObjC++ 宿主可执行文件 + 静态库 `libwolf_shell.a`（`crate-type = ["rlib", "cdylib", "staticlib"]`），`wgpu 30.0.1` `Metal` 后端；部署目标 **iOS 15.0+**、`arm64`、`PRODUCT_BUNDLE_IDENTIFIER = com.inusuku.imoutolife`、Bundle 可执行名 `ImoutoLife`（IPA 内路径 `Payload/ImoutoLife.app/ImoutoLife`）。
- **Rust `staticlib` 链接**：`project.yml` 用 `LIBRARY_SEARCH_PATHS` 指向 `$(SRCROOT)/../target/aarch64-apple-ios/release-dist`（可用 `WOLF_LIB_DIR` 覆盖），并通过 `-force_load $(WOLF_LIB_DIR)/libwolf_shell.a` 保证 Rust `#[no_mangle]` FFI 符号不被静态归档裁剪；`.a` 归档不携带 `#[link]` 的框架/库参数，链接行按 `rustc --print native-static-libs` 完整列出系统框架 `Metal`、`QuartzCore`、`UIKit`、`Foundation`、`CoreFoundation`、`CoreGraphics`、`CoreText`、`AVFoundation`、`AVFAudio`、`AudioToolbox`、`CoreAudio`、`UniformTypeIdentifiers`、`GameController` 及 `-lc++`、`-lobjc`、`-liconv`（缺 `AVFAudio` 或 `-liconv` 会报未定义符号）。
- **Bundle 标识与安全区/方向**：`Info.plist` 声明 `LSRequiresIPhoneOS=true`、`MinimumOSVersion=15.0`、`UIFileSharingEnabled=true`、`LSSupportsOpeningDocumentsInPlace=true`（「文件」App 可直接管理 `Documents/Save/`）、`UIStatusBarHidden=true`、`UIViewControllerBasedStatusBarAppearance=true`。屏幕方向同时由 `Info.plist` 与 Rust `WindowExtIOS::set_valid_orientations(ValidOrientations::Landscape)` 锁定为横屏，禁止 Portrait。

### 7.1 启动入口与 `UIApplicationMain` 归属（硬约束）

- `winit 0.30.13` iOS 后端的 `EventLoop::run_app` 内部自行调用 `UIApplicationMain(argc, argv, nil, nil)`，并在调用前断言 `UIApplication.sharedApplication` 尚不存在。
- 因此 `ios-shell/Sources/main.m` **只调用 `wolf_shell_ios_main()` 并返回其 `i32` 退出码**，绝不自行调用 `UIApplicationMain`，也不安装自建窗口的 `AppDelegate`。
- `WolfIosHostBridge` 的 `+load` **只做** `NSNotificationCenter` 监听注册与 `UIView.safeAreaInsetsDidChange` 方法交换，**禁止在 `+load` 中访问 `UIApplication.sharedApplication`**（否则 winit 启动断言直接 panic）。**禁止全局 swizzle `UIViewController` 基类**的 `prefersStatusBarHidden`/`prefersHomeIndicatorAutoHidden`/`preferredScreenEdgesDeferringSystemGestures`（会波及 `UIDocumentPickerViewController` 等系统弹窗），只对 `WinitUIViewController` 定点 `class_replaceMethod`。`UIApplication` 访问只发生在 `DidFinishLaunching` / `DidBecomeActive` 等通知回调或之后创建的定时器里；0.5s 保底定时器在 `WinitUIViewController` 挂钩完成且窗口就绪后自动停止，并在 `DidEnterBackground` 主动 invalidate 置空。
- `wolf_shell_ios_main()`（`crates/wolf-shell/src/ios_entry.rs`）在 UI 主线程运行：
  1. 解析 `<NSBundle.mainBundle.resourcePath>/Data` 作为 `data_root`（直接只读访问 / `mmap` `Data/media.pak`，**零首次解压拷贝**；回退 `current_exe().parent()/Data`）。
  2. 解析 `home`（`$HOME` 或 `NSHomeDirectory()`）：
     - `save_dir = ~/Documents/Save`（自动 `create_dir_all`；仅当目标不存在时用 `create_new` 原子复制 `Data/Save/System.sav` 初始种子，**绝不覆盖玩家已有 `System.sav`**）；
     - `config_dir = ~/Library/Application Support/ImoutoLife`（存放 `frontend.cfg`、飞行记录/崩溃日志，避免出现在「文件」App 的 `Documents/` 根目录）。
  3. 构造 `LaunchOptions { data_root, save_dir, config_dir, touch_mode: true, idle_throttle: None, .. }`，调用 `app::run_ios(opts)` -> `EventLoop::new()` + `run_app(&mut DesktopApp)`。

### 7.2 Rust 与 ObjC 之间的 C ABI 符号表

Rust `wolf-shell` 导出（由 `ios-shell/Sources/WolfIosHostBridge.h` 声明，`main.m` / `WolfIosHostBridge.m` / `WolfIosFilePicker.mm` 调用）：

| 符号 | 签名 | 语义 |
| --- | --- | --- |
| `wolf_shell_ios_main` | `fn() -> i32` | 唯一启动入口（见 §7.1） |
| `wolf_ios_set_safe_area_insets` | `fn(i32, i32, i32, i32)` | 物理像素 `left/top/right/bottom`，写入 `mobile_host` 后由 `app.rs` 统一换算为逻辑安全区并驱动 `QuickDock` 右栏避让与左缘侧滑热区 |
| `wolf_ios_notify_lifecycle` | `fn(i32)` | `0=WillResignActive`、`1=DidEnterBackground`、`2=WillEnterForeground`、`3=DidBecomeActive`、`4=DidReceiveMemoryWarning` |
| `wolf_ios_notify_audio_interruption` | `fn(bool, bool)` | `began` / `should_resume`，映射到 `mobile_host` 音频中断状态机 |
| `wolf_ios_notify_audio_route_lost` | `fn()` | 拔耳机/断蓝牙（`OldDeviceUnavailable`）与媒体服务重置：立即暂停、置 `audio_route_needs_restart`、发一次可点击恢复提示 |
| `wolf_ios_picker_result` | `fn(u64, *const c_char, i32)` | `request_id`、路径（取消/出错可为空串）、`status`（`0` 成功、`1` 取消、`2` 错误且 path 为错误信息）；仅复制字符串入队即返回，零阻塞 |

ObjC `ios-shell/Sources/WolfIosFilePicker.mm` 导出（Rust `ios_entry` 在 iOS 下调用）：

- `void wolf_ios_present_import_picker(uint64_t request_id)`（非阻塞，内部 `dispatch_async` 到主队列呈现）
- `void wolf_ios_present_export_picker(const char *source_path, const char *suggested_name, uint64_t request_id)`（同步复制字符串后立即返回，后台流式准备临时文件再回主队列呈现）
- `void wolf_ios_cancel_picker(void)`（提升 `g_minValidRequestId` 下限、关闭当前 sheet、清理 `exportTempDir`；不回调结果）

### 7.3 跨端 `mobile_host.rs` 与后台防杀闭环

- `crates/wolf-shell/src/mobile_host.rs` 零 `unsafe`、全平台可编译可单测，承载 `SafeAreaInsets`、`SafImportResult`/`SafExportResult`、`AndroidAudioState`（跨端复用）与 `MobileHostBridge`（`android_entry.rs` 以类型别名/重导出保留 `AndroidHostBridge`、`AndroidAudioState`、`host_bridge()` 兼容符号，既有 Android 单测不变）。
- `app.rs` 提供 `pub const IS_MOBILE: bool = cfg!(any(target_os = "android", target_os = "ios"));`；`sync_audio_lifecycle` / `should_pause_audio` / `maybe_resume_audio_after_noisy_input` / 安全区下发与内存回收在 `IS_MOBILE` + `mobile_host` 上统一，平台差异仅限 JNI（Android）与 FFI/对象选择器桥接（iOS）。
- **挂起（`WillResignActive`/`DidEnterBackground`、winit `suspended`）**：
  - iOS 分支**不 detach surface、不丢弃 `UIWindow`**，保留 `CAMetalLayer` 挂载；
  - 置 `app_suspended = true`、`rendering_suspended = true`，清理触控/侧滑/手柄保持态、`on_focus_lost(true)` 保存中断恢复快照、`persist_dirty_settings()` 落盘 `System.sav` 脏设置与 `frontend.cfg`；
  - 暂停音频，并调用 `renderer.wait_idle()`（`device.poll(PollType::Wait, timeout=2s)`）排空全部在途 Metal 命令缓冲；
  - 挂起期间 `about_to_wait` 在轮询完宿主信号/文件选择器结果后直接 `ControlFlow::Wait` 返回（不推进逻辑、不提交 GPU），`WindowEvent::RedrawRequested` 与 `try_recover_device_lost` / `render_tick_frame` / `render_only_frame` 同样受 `rendering_suspended` 门控，**后台期间绝不提交 `MTLCommandBuffer`**（规避 `0xdead10cc` 与后台 GPU 强杀）。
- **回前台（`DidBecomeActive`、winit `resumed`）**：
  - 复用既有窗口走 `resume_ios_existing_surface`：`reconfigure_surface()`（重查 surface capabilities、调和 format/presentMode/latency/尺寸后重新 `surface.configure`）、`update_ios_refresh_modes()`、`ios_display::apply_ios_target_fps(ios_display::last_ios_target_fps())` 重放 ProMotion 提示；
  - 音频先 `engine.request_stream_rebuild()` 再由 `sync_audio_lifecycle()` 依据前台/焦点状态恢复播放或保持暂停（路由丢失后的未恢复中断需用户点击屏幕恢复）；
  - 重置 `next_frame`/`next_wake`/`next_render` 为当前时间（不追补后台经过的逻辑帧），恢复渲染。
- **内存警告**：winit `ApplicationHandler::memory_warning` 与 `wolf_ios_notify_lifecycle(4)` 双通道触发 `session.trim_memory_caches()` 与 `renderer.trim_text_atlas()`；winit iOS `WindowExtIOS` 设置 `ValidOrientations::Landscape`、`prefers_status_bar_hidden=true`、`prefers_home_indicator_hidden=true`、`preferred_screen_edges_deferring_system_gestures=ScreenEdge::ALL`，ObjC 侧对 `WinitUIViewController` 类再做幂等 `class_replaceMethod` 兜底并转发 `safeAreaInsets * contentScaleFactor` 物理像素。

## 8. 存档导入导出、`Info.plist` 安全与字体/内存

### 8.1 标题页与存档目录

- `ShellSession` 初始化与 `reload_after_save_transfer` 重建 `Game` 后均调用 `game.set_title_quit_enabled(!cfg!(target_os = "ios"))`：iOS 标题页隐藏「退出游戏」按钮与命中区（对齐 Godot iOS 版 `wolf-gdext/src/lib.rs`）。
- `Documents/Save/` 通过 `UIFileSharingEnabled` + `LSSupportsOpeningDocumentsInPlace` 暴露给「文件」App 和 iTunes/Finder；`Info.plist` 中 `Data/` 在 Bundle 只读区，不进 `Documents/`。

### 8.2 应用内 `.zip` / `.sav` 导入导出闭环

双端共享 `ShellSession` 同一套暂存、大小校验、ZIP/`.sav` 魔数嗅探、备份/`.prev`、原子解包、确认/选槽弹窗与 Toast：

- **导出（iOS）**：`trigger_save_export`（`cfg(any(android, ios))` 分支）先经 `stage_export_save_zip` 原子写入 `<config_dir>/saf_export_pending.tmp`（64 MiB 上限，`suggested_name = "ImoutoLife-saves.zip"`）并压入 `mobile_host` 的 `PickerRequestQueue`；`app.rs` 出队调用 `wolf_ios_present_export_picker`。ObjC 在 `O_NOFOLLOW` + `fstat` 普通文件检查后将暂存 zip 复制到 `NSTemporaryDirectory()/ImoutoLife-export-<UUID>/ImoutoLife-saves.zip`（确保 `.zip` 后缀供 UTI 识别），用 `UIDocumentPickerViewController initForExportingURLs:` 呈现；系统完成导出后 delegate 清理 `exportTempDir` 并以 `status=0` 回调，取消回调 `status=1`，失败回调 `status=2`。Rust 侧统一走 `handle_saf_export_result`（清理 `<config_dir>` 暂存、弹出「导出完成」或错误 Toast、静默处理取消）。
- **导入（iOS）**：`wolf_ios_present_import_picker` 用 `initForOpeningContentTypes:@[UTTypeData] asCopy:NO`（不向 `Documents/Inbox` 落副本），经 `NSFileCoordinator` + security scope 在串行后台队列流式复制到 `NSTemporaryDirectory()/ImoutoLife-import-<UUID>-<原名>`（严格 64 MiB 上限，超限删除半成品）；Rust `mobile_host` 按 `request_id` 匹配 armed 类型（单调递增 `request_id`、600s 过期淘汰、重复回调去重、未知/过期 `request_id` 直接丢弃且只安全清理匹配前缀的直接 temp 普通文件），转成 `SafImportResult` 交给 `handle_saf_import_result` 复用 SAF 校验、确认/选槽弹窗与后续解包清理。
- `WolfIosFilePicker.mm` 保留 Godot 版单调 `request_id` 防乱序、`g_minValidRequestId` 下限、防重复呈现 `g_activePicker`、1s 呈现看门狗、侧滑关闭（`presentationControllerDidDismiss` -> `status=1`）与 `wolf_ios_cancel_picker` 取消清理；宿主启动时还异步清扫 `NSTemporaryDirectory()` 中超过 24 小时的 `ImoutoLife-import-*` / `ImoutoLife-export-*` 残留。

### 8.3 iOS CJK 字体回退与 Apple 真实内存占用

- 字体优先级（`crates/wolf-shell/src/font_loader.rs`）：内置 `Data/Lolita.ttf`（及紧随其后的可选注入 `Data/NotoSansCJKsc-Bold.otf`）最高优先；iOS 缺字/主字体回退先探测 `/System/Library/Fonts/LanguageSupport/PingFang.ttc` 与 `/System/Library/Fonts/Core/PingFang.ttc`，再通过 CoreText `CTFontCreateWithName`（`PingFangSC-Semibold` / `PingFangSC-Regular`）+ `CTFontCopyAttribute(kCTFontURLAttribute)` 解析系统苹方 URL（`CFURLCopyFileSystemPath` POSIX 路径，所有 `Create`/`Copy` CF 对象严格 `CFRelease`）。`discover_ios_cjk_fallback()` 同时供主字体回退与 `session.rs` 懒加载 CJK 回退使用。
- 内存统计（`crates/wolf-shell/src/perf_stats.rs`）：`current_process_rss_bytes()` 在 `macos/ios` 通过 `mach_task_self_` + `task_info(TASK_VM_INFO)` 读取 `task_vm_info_data_t.phys_footprint`（与系统 Jetsam 一致的物理占用口径；结构体大小 376、`phys_footprint` 偏移 144 由编译期 `const assert` 锁定，并用 `offset_of!` 校验 `count` 覆盖下限）。

## 9. 构建、CI、审计与注入全量 IPA

- **构建 Rust 静态库**：`bash tools/build-shell-ios.sh`（默认 `cargo rustc --profile release-dist --target aarch64-apple-ios -p wolf-shell --lib --crate-type staticlib`，校验 `target/aarch64-apple-ios/release-dist/libwolf_shell.a` 非空并输出大小/SHA-256；支持 `--profile`、`--check-only`、`--dry-run`）。必须显式限定 `--crate-type staticlib`：不能只用 `cargo build`（会连带构建 `crate-type` 里的 `cdylib`，`libwolf_shell.dylib` 独立链接时无法解析 Xcode ObjC 宿主提供的 `wolf_ios_*_picker` 符号）。
- **打包无数据无签名 IPA**：`bash tools/package-shell-ios.sh` 执行 `xcodegen generate` 与 `xcodebuild ... -sdk iphoneos CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO`，用 Python `zipfile` 将 `ImoutoLife.app` 以 `Payload/ImoutoLife.app/...` 写入 `ImoutoLife-<version>-shell-ios-arm64-unsigned.ipa`（`ZipInfo.external_attr` 保留 Unix 可执行权限位、`create_system = 3`），生成 `SHA256SUMS.txt` 并自跑 `release_audit.py`。脚本拒绝任何 `Data/`、`*.sav` 或 `SaveData*.sav` 进入 engine-only IPA；支持 `--app-dir` / `--skip-build` 等离线测试参数。
- **CI**：`.github/workflows/ios-shell-unsigned.yml`（`workflow_dispatch` 输入 `version`、`request_id`，`macos-15`）安装 `aarch64-apple-ios` 与 `xcodegen`，先跑 `WOLF_RENDER_BACKEND=metal cargo test -p wolf-render` 验证 Metal 下 4 个 WGSL 与 Pass 2.5，再执行 `tools/build-shell-ios.sh` 与 `tools/package-shell-ios.sh` 并上传 artifact `ImoutoLife-<version>-shell-ios-arm64-unsigned`（无签名 IPA + `SHA256SUMS.txt`）。既有 Godot 工作流 `.github/workflows/ios-unsigned.yml` 在过渡期保留不动。
- **审计**：`python3 tools/release_audit.py --platform ios-shell` 校验 IPA 命名、`SHA256SUMS.txt` 摘要一致、单一 `Payload/*.app`、零 `SaveData*.sav`、engine-only 不含 `Data/` 游戏资产，并用 `plistlib` 读取包内 `Info.plist` 核验仅横屏 `UISupportedInterfaceOrientations`（含 `~ipad`）与 `CADisableMinimumFrameDurationOnPhone == true`。
- **注入本地数据成为可装机的 full IPA**：
  - `python tools/package/ios_actions.py --flavor ios-shell ...`（新增 `--flavor {godot,ios-shell}` 参数，默认 `godot` 行为与函数默认参数完全不变；`flavor="ios-shell"` 只 dispatch/拉取 `ios-shell-unsigned.yml` 的 `ImoutoLife-<version>-shell-ios-arm64-unsigned` artifact，安全解包并核对内层 IPA 的 `SHA256SUMS.txt` 哈希，不下载 Godot 模板）。新增 `--inject-data-dir <staged_clean_Data> --inject-out <full.ipa> [--inject-font <otf>] [--force]` 可在拉取后直接调用 `inject_into_ipa` -> `tools/package/ios_inject_data.py` 注入并打印 `IOS_INJECT_OK ipa=...`（`--inject-data-dir` 需要已是干净暂存目录，不含 `SaveData*.sav`）。
  - `tools/package_tui.py` 新增 `ios-shell` profile（`--profile ios-shell` 或 TUI 高级菜单键 **`8`**；既有菜单键 `0`–`7` 与 `all`/`release` 宏不变）：先跑 `ios_actions.py --flavor ios-shell`，再复用既有 `tools/inject-ios-data.sh` 干净暂存链路（`release_data.py stage-ios` + `media.pak` + 干净 `System.sav` + 文本清理/字体 + `ios_inject_data.py`）产出 full IPA 到 `work/out/dist/ios-shell-full/<version>/ImoutoLife-<version>-shell-ios-arm64-full.ipa` 并更新 `SHA256SUMS.txt`。全量 IPA 用 `release_audit.py --platform ios --dist <full.ipa>`（核对含 `Data/`）审计；engine-only IPA 用 `--platform ios-shell` 审计，两套目录互不混放（默认 `work/out/dist/shell-ios/<version>/` 与 `work/out/dist/ios-shell-full/<version>/`）。
- **发布红线不变**：Actions artifact 只是 engine-only 内部构建产物；未经用户当轮明确验收授权，禁止打 `v*` tag、禁止建/改 GitHub Release；即使授权发布，Release 也只能挂注入 Data 的 full IPA，严禁挂 engine-only IPA。
