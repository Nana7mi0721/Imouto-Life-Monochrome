# M10 支线：QuickDock 门控与安全区 / 全局游戏文本 Pass 2.5 / 全平台高帧率（基于 `d707b8a3`，未发版）

- 工单：`docs/reviews/work_order_d707b8a3_quickdock_hidpi_text_high_fps.md`（基线提交 `d707b8a3952fbaf101e9bd1e2c1e85e8fc95cdd1`）。
- 架构前提：Windows / Linux / macOS / Android 运行纯 Rust `wolf-shell`（`wgpu`）；iOS 后续宿主同样切纯 Rust `wolf-shell` + `wgpu` Metal，不再投入 Godot iOS 高刷。
- 红线保持：六项引擎契约（`mouse_consumed_bits`、`CE279 v90`、`Opcode 122 0xFF00`、`CP932 veto`、Balloon `19500..=19503` / `TextQuadKey`、移动端 `sensorLandscape`）零改动；`wolf-render` 保持 `#![forbid(unsafe_code)]`，`wolf-shell` 保持 `#![deny(unsafe_code)]`（FFI 仅限受控桥接模块的局部 `#[allow(unsafe_code)]`）；零新增 crate、不升级依赖；`ImoutoBench` 仓库与 `work/Data/Save` 零售基线不动；未创建 `v*` tag、未发布 Release。

## Wave 1：QuickDock 门控与安全区 + 发行加固

- `Game::blocking_system_menu_active()`（`crates/wolf-game/src/game.rs`）：仅当 `save_grid_active()`（CE131）或 VM 实例 `event ∈ {14, 95, 132, 301, 303}` 时返回 `true`；普通对话、选项与地图 `ActionKey` 返回 `false`；`in_submenu()` 对外语义不变（复用该谓词合并原有判断）。
- `ShellSession::sync_quick_dock_state()` 增加 `!game.on_title_screen()` 与 `!game.blocking_system_menu_active()`；隐藏时 `collapse()` 并 `reset_input()`（清空已跟踪触点），隐藏态 `on_touch_down` 直接 `Ignored`；`ShellSession::open` 初始 `quick_dock.visible` 使用同一门控条件，避免启动帧先闪一帧工具浮窗。
- `QuickDockState` 保存四向逻辑安全区（`left/top/right/bottom_inset_logical`），`collapsed_rect` / `expanded_panel_rect` / `button_rect_shifted` / `collapse_button_rect_shifted` 同时应用右移与顶部下移钳制（`y = base.y.max(top + 8.0).min(LOGICAL_H - base.h - 8.0)`），SDF 绘制与命中测试同源；左缘侧滑起点区间 `[0, left_inset + EDGE_ZONE_WIDTH]` 与右侧 inset 在 `app.rs` 与 `session.rs` 统一经 `set_safe_area_insets_logical` 下发。
- 工具链加固：
  - `tools/package-shell.sh` 实构建与 dry-run 均显式注入 `WOLF_REQUIRE_WIN32_RES=1`，DPI 清单/资源嵌入失败直接中止构建。
  - `tools/release_audit.py` 把 `FORBIDDEN_SAVE_RE` 提升为跨平台规则（目录与 zip/apk/ipa 归档条目统一拦截 `SaveData*.sav`，不误伤 `System.sav`）；`windows-archive` 目录要求顶层至少一个 `.zip` 或 `.exe` 载荷，且 `SHA256SUMS.txt` 覆盖全部顶层普通发行文件（覆盖缺失与 hash 错误独立报错）。
  - `tools/package-shell-android.sh` 拒绝 `--ks-pass` / `--ks-pass=...`（错误信息含迁移说明且不泄露密码），新增 `--ks-pass-file`（取首行、兼容 CRLF/无尾换行），与 `IMOUTO_KEYSTORE_PASSWORD` / `IMOUTO_KEY_PASSWORD` 优先级明确。
  - `.github/workflows/ci.yml` 为 `godot-headless` 的 `Godot_v4.7.2-stable_win64.exe.zip` 固定 SHA-256 `731980f9608d61333e5baf54a2ef17210acc7a538446c0cb9969f002aca1e953`（真实下载实算 + 官方 `expanded_assets/4.7.2-stable` 交叉核对一致），解压前 `sha256sum -c` 校验失败即删除并退出非零；`tools/test_ci_workflow.py` 用 stub `curl` 实跑通过/篡改/错 pin 三分支。

## Wave 2：游戏文本高清渲染（Pass 2.5）

- 通道顺序（`crates/wolf-render/src/renderer.rs`）：
  `Pass 1 (1024×576 self.frame)` → `Pass 2 (Blit 居中视口)` → **`Pass 2.5 (物理分辨率游戏文本，game viewport scissor 裁剪)`** → `Pass 3 (EyeCare 全屏乘法)` → `Pass 4 (Shell UI)`。Pass 2.5 在 EyeCare 之前，故文字与画面同步受暖纸/夜间滤镜染色。
- `text.rs` `MAX_SIZE_PX` `256 → 512`；新增 `map_text_item_to_physical`（`offset + pos*scale`、`size_px*scale`、描边宽度 `(w*scale).round().max(1.0)` 保持整数笔画均匀；WOLF 1×1 退化框保留 `AUTO_BOX_THRESHOLD` 哨兵避免在 3x 下被误判为固定小框）与 `logical_item_bounds`（含描边半径的逻辑包围盒）。
- `Renderer` 新增 `game_hidpi_text: Option<TextRenderer>`（懒创建、`swapchain_format` + `ui_target`、共享 `installed_fonts` 零拷贝）与 `game_hidpi_text_items: Vec<TextItem>`。`draw_paged_scene` 接收全部 `LayeredText`（保留 `z` 与逻辑 `rect`），在 `present()` / `capture_swapchain_rgba()` 内动态分流：
  - 帧级守卫：非交换链帧 / `freeze()` 当帧、`set_text_capture_pending(true)`、`OverlayKind::Frozen`、`OverlayKind::Colour` 且 `alpha > 0`、`scale <= 1.0 + 1e-3`、未装字体、非 paged 模式或显式关闭时整帧走 Pass 1。
  - 项级守卫：存在更高 `z` 可见精灵（含 `Mul`）或更高 `z`（或无固定 Z、在文本之后绘制的）逻辑 SDF 与该文本逻辑包围盒相交 → 该文本回 Pass 1；若 Pass 2.5 候选与留在 Pass 1 的文本包围盒相交，为避免跨通道文字次序颠倒也回 Pass 1。
  - 错误守卫：`game_hidpi_text` 字体初始化或 `prepare` 失败时强制全部文本回 Pass 1 并重新 `prepare`，绝不丢字。
  - `present()` 稳态复用上一轮分流 mask，避免每帧重复 `rebuild_paged_plan`；`has_missing_glyphs` / `combined_missing_glyphs` 纳入 Pass 2.5 统计，缺字懒加载链路不受影响。
- 快照与截图不丢字：`present()` 记录上一呈现帧进入 Pass 2.5 的逻辑文本 `last_hidpi_logical_items`；`freeze()` 在复制 `self.frame` 后把该列表经 `logical_composite_text` 合成进 `frozen` 纹理；`capture_rgba()` / `capture_rgba_filtered()` 在有 Pass 2.5 文本时写入 `filtered_frame` 暂存副本再读回（不污染 `self.frame` 本身）。因此转场冻结快照和逻辑读回都不会丢高清文本，文字也不会浮在黑幕上。
- `crates/wolf-render/tests/hidpi_game_text.rs`（真实 GPU 离屏合成读回）覆盖：scale=2.0 无遮挡进 Pass 2.5（Pass 1 `text_stats.items == 0`）且 Night / WarmPaper 染色比例正确、黑边 letterbox 纯黑零溢出、scale=1 回 Pass 1；高 Z 绿色精灵覆盖红色文字自动回 Pass 1 并完全遮挡、低 Z 精灵不遮挡；黑幕（alpha=1）与半黑淡出（alpha=0.4）压暗/遮住文字、`freeze()` 快照含文字、`capture_rgba` 不丢字、`capture_pending` 开关生效。

## Wave 3：逻辑 60 Hz 与渲染解耦的全平台高帧率

- 纯模型（`crates/wolf-shell/src/frame_pacing.rs`）：
  - `RefreshPlatform { Desktop, Android, Ios }`、`RefreshCap { Auto, Hz60, Hz80, Hz90, Hz120 }`。
  - `available_fps_tiers`：Desktop 恒含 60、`max_hz >= 88.5` 加 90、`>= 118.5` 加 120；Android 恒含 60、仅 `[88.5, 91.5]` 有模式才加 90、仅 `>= 118.5` 加 120（60/120 LTPO 不开放 90）、空列表回退 `[60]`；iOS 60 Hz `[60]`、ProMotion `[60, 80, 120]`，绝不开放 90。
  - `default_target_fps`：Desktop 取最高档，移动端 60。`resolve_frame_rate` 优先级：CLI `--fps-tier`（`60`/`high` 强制 60 Hz；`med`/`low` 走 30/15 stride 2/4）> 显式 `target_fps`（夹紧到当前 `tiers`）> 旧配置 `fps_tier=med/low` > 外部 `--config-dir` 中显式 `fps_tier=high`（ImoutoBench `wolf_shell_bench_cfg` 锁 60 Hz）> 平台默认（PC 高刷默认、移动端 60）。实查 ImoutoBench `configs/pc_targets.json` 确认其以 `--config-dir .../wolf_shell_bench_cfg` + 配置内 `fps_tier=high` 启动且不传 `--fps-tier`，该分支正好锁住 60 Hz 口径。
- 配置与 CLI：`frontend.cfg` 新增 `target_fps=auto|60|80|90|120`（序列化保留 `fps_tier` 兼容旧版，`merge_for_save` 在 CLI `--fps-tier` 覆盖期间不覆盖用户持久化 `target_fps`）；`cli.rs` 帮助文本补充 `60` 及锁 60 Hz 说明。
- 循环解耦（`app.rs` + `session.rs`）：`LOGIC_FRAME_TIME = 16_667 µs`、`MAX_CATCHUP_TICKS = 4` 不变；`logic_ticks_due_ns` 在渲染唤醒早于逻辑截止时返回 0 tick（绝不提前跑逻辑）；渲染按 `render_interval = 1e9 / effective_fps ns` 经 `render_only`（`render_frame(update_idle=false)`）提交呈现，更新触控水波纹与 Pass 4 UI；静止 `idle_throttle` 时仍回落 `IDLE_THROTTLE_WAIT` 并抑制无谓中间呈现。桌面非 60 Hz 高刷 `spin_lead` 夹紧 `min(spin_lead, render_interval / 4)`；Android/iOS `high_precision = false` 且 spin lead 为 0。`simulate_decoupled_pacing` 1 秒测试：120 Hz 渲染 120 帧、60 Hz 逻辑严格 60 tick（90 Hz 90 帧 / 60 逻辑，60 Hz 60/60）；另有 session 测试证明连续 `render_only` 不增加 `frame_index` 与 `playtime_frames`。
- PC 显示器热切换：`resumed` 窗口创建后、`WindowEvent::Moved` / `ScaleFactorChanged` 时从 `current_monitor().video_modes()` 读取 `refresh_rate_millihertz()`（空则回退显示器 `refresh_rate_millihertz()`），更新 `available_fps_tiers(Desktop)`；拖到 60 Hz 屏时 `effective_target_fps` 降到 60 但不改写保存的 `target_fps` 偏好，拖回高刷屏自动恢复；面板显示实时同步。
- Android（`MainActivity.kt` + `android_entry.rs` + `app.rs`）：启动/`onResume`/`DisplayListener.onDisplayChanged` 上报同物理分辨率 `supportedModes` 刷新率数组（JNI `nativeNotifySupportedRefreshRates([F)V`）；公开 `applyTargetFrameRate(F)` 切 UI 线程执行 API 30/31+ `Surface.setFrameRate`（`FIXED_SOURCE`，31+ 带 `CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS`）与 API 23+ 同分辨率 ±1.5 Hz 最近模式 `preferredDisplayModeId`。`app.rs` 按上报档位过滤并在档位/目标变化及 Surface 重建/尺寸变化时经 JNI 应用目标帧率。
- iOS Rust + Metal（`ios_display.rs`、`app.rs`、`docs/IOS_METAL_SHELL.md`）：纯 Rust 层 `clamp_ios_target_fps` / `apply_ios_target_fps` 仅允许 `{60, 80, 120}`（最近档平局取小，`90 → 80`）；iOS FFI 层读 `UIScreen.mainScreen.maximumFramesPerSecond`，并以零新增 crate 的 libobjc FFI 创建常驻 `CADisplayLink`（加入 `NSRunLoopCommonModes`）设置 `preferredFrameRateRange = {min, max, preferred} = fps`；`wgpu` Metal 侧为 `PresentMode::AutoVsync`。文档固化 Xcode `platforms/ios/` 必备 `Info.plist` 项 `CADisableMinimumFrameDurationOnPhone=true` 与严禁 `spin_until` 忙等的约束。
- 快捷设置第 6 行「帧率上限」：`QuickSettingsRow::COUNT` `5 → 6`，`PANEL_RECT` 高度 `372 → 428`（6 行均在面板内、互不重叠且高于页脚分割线，6 行控制框热区无重叠无越界有专项测试）。60 Hz-only 显示 `60 FPS（屏幕上限）`、点击/步进不切换并弹 Toast `当前屏幕仅支持 60 Hz`；多档按当前 `tiers` 循环，立即生效、写 `frontend.cfg` 并弹 `帧率上限：{fps} FPS`。F5 / `W` 改为与面板一致的可用档位循环（清掉冲突的旧 Med/Low 步进与 CLI 覆盖），保持面板显示同步。

## 验证与未闭环项

- 已通过：`cargo fmt --all -- --check`；桌面 `cargo clippy --workspace --all-targets -- -D warnings`（含 `--features windows-subsystem`）；Android `bash tools/build-shell-android.sh --check-only`（`aarch64-linux-android` clippy `-D warnings`）；iOS `cargo check -p wolf-shell --lib --target aarch64-apple-ios`；`:app:compileDebugKotlin --offline` `BUILD SUCCESSFUL`（`javap` 核对 `(F)V` / `([F)V` 签名）；隔离离线 `cargo test --workspace --no-fail-fast` 全绿；`wolf-cli verify` `PASS 64 / 1 SKIP`；`release_audit.py --repo-scan` `REPO_AUDIT_OK leaks=0`；Python `tools` **71/71**、`tools/package` **112/112** 通过（Windows 本机无 `python3` 命令，用 `python` 并设 `PYTHONUTF8=1` 避开既有 `bench-shell.py` 管道 cp936 输出 `§` 解码失败；不加 UTF-8 模式时该 1 项 `test_bench_shell` 既有用例报错，与本工单无关）。
- 默认（实数据路径）`cargo test --workspace --no-fail-fast` exit 101，11 项红全部为既有夹具/数据差异，非本轮回归：9 项要求 `work/Data/Save/SaveData01.sav` 存在（而发行红线要求该目录仅保留零售 `System.sav`）的读档/夜间循环用例、既有 `m18_t18_regressions::hidden_and_transparent_pictures_do_not_report_hover`（1 vs 0）、读 Steam 实机存档数值的 `wolf-save/tests/typed.rs::the_tables_hold_the_numbers_the_game_ships`。跑完已清除测试生成的 `System.sav.prev`，`work/Data/Save/` 恢复仅零售 `System.sav`（sha256 `aaf62fc5…`）。
- **未在真机/实屏验证**：PC 1440p/4K 窗口下文字锐利度与 120 Hz 实机流畅度目视；Android 15+ 真机开发者选项「显示刷新率」下 60→120→60 叠加层切换；iPhone ProMotion 实机 80/120 Hz（还需 `platforms/ios/` Xcode 宿主按文档接入 `Info.plist` 与 Metal 呈现后实测）。常规空间清理后 `du -sh .` = **4.8G**（`work` 3.1G、`work/Data` 182M、`target` 685M）。
