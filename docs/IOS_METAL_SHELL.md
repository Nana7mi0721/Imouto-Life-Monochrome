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
