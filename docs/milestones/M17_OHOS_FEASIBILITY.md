# M17 HarmonyOS NEXT 可行性

2026-12-30，从 `6aabdf9` 接续[五端任务书](../release/MULTIPLATFORM_RELEASE_TASKS.md)。本项目的 OHOS 平台隔离及开发检查完成，可行性结论为**暂缓完整宿主移植，后续先验证独立 GLES 首帧**。当前没有 ArkTS 入口、可运行的原生宿主或 HAP。M17-01 的源码隔离可以关闭，M17-02 的可运行验证受工具链和第三方后端阻塞，安装、首帧、触摸、音频、持久化及后台恢复均未验证。

本轮同时补齐 M15 最终独立复核与 M16 字体、布局、呈现统计及诊断的补充复核。真实候选构建、设备、性能及干净账户验证依用户约定集中到[统一验收](../release/COMBINED_ACCEPTANCE.md)，不再逐阶段询问打包。

## 平台隔离

实际执行 `rustc --print cfg --target aarch64-unknown-linux-ohos`，结果为 `target_os="linux"`、`target_env="ohos"`、`target_family="unix"`。Cargo 与全部桌面后端直接引用统一限定 Windows、macOS 或非 OHOS 的 Linux。

| 检查 | 改动前 | 改动后 |
|---|---|---|
| rfd 0.17.2 | OHOS 误选桌面对话框 | 不在 OHOS 普通依赖树 |
| gilrs 0.11.2 / gilrs-core 0.6.8 / libudev-sys 0.1.4 | OHOS 误选桌面手柄 | 不在 OHOS 普通依赖树 |
| 平台能力 | Linux 桌面能力 | Harmony 移动能力，禁桌面图标、窗口几何持久化和同步原生对话框 |
| 运行路径 | Linux XDG 默认布局 | 原生宿主未接入前明确拒绝解析，显式路径覆盖也不能绕过 |
| 旧档冲突选择 | 迁移函数直接引用 rfd | 桌面条件与移动回退互补 |
| 普通 Windows、macOS、Linux | 使用 rfd / gilrs | 保留，真实依赖树已核对 |
| Android / iOS | 无桌面依赖 | 保持，真实依赖树已核对 |

独立复核发现迁移对话框 cfg 仍可能使 OHOS 引用已移除的 rfd，确认为一项 P1，主代理修复后经原线程关闭。回归按三个目标实际 cfg 在本机编译生产函数体，不提供 rfd，并引用所选函数以检查存在性。复核在内存中恢复旧条件，OHOS 明确触发 E0432；修复后三端通过。此检查不等于 OHOS 目标编译或链接。

## 首个失败与第三方限制

[开发探针](../../tools/build-shell-ohos.sh)不安装或下载工具，不构建候选，不执行 hvigor 或设备工具。帮助和预览只用 Bash 内建命令；检查使用本地工具链和 `cargo tree --offline --frozen`，输出经过限制。用法及退出码见 [platforms/harmony/README.md](../../platforms/harmony/README.md)。

本机 Windows x86_64，活动 rustc / Cargo 为 1.100.1。rustc 识别 OHOS arm64 目标，但没有安装该目标的标准库。实际探针退出 1，第一项为 `BLOCKED rust-std missing for aarch64-unknown-linux-ohos`。有限已知路径及环境入口也未找到完整 SDK、hvigor、DevEco 启动器或 hdc；没有实测版本，不宣称整台机器绝对不存在。未执行 OHOS 全栈编译，因此没有把推断的第三方失败顺序写成编译实测。

| 当前依赖 | 缓存源码与依赖树结论 | 后续工作 |
|---|---|---|
| winit 0.30.13 | OHOS 落入 Linux 窗口分支，仍有 X11 / Wayland；缺 ArkUI 事件循环 | UIAbility / XComponent 生命周期、触控与受控原生接口；适配渲染器当前 Arc<Window> 接口 |
| cpal 0.18.2 | 经 wolf-audio 选择 ALSA / alsa-sys，无 OHAudio host | 隔离设备层，以合成 PCM 验证 OHAudio |
| wgpu-hal 30.0.1 | GLES/EGL 识别 OhosNdk；Vulkan 窗口表面分派缺对应路径 | 先显式 GL 验证原生窗口生存期、尺寸变化、呈现与销毁 |
| ArkTS / N-API / 原生桥接 | 尚无可编译宿主工程 | 明确实例、线程、所有权、错误码和 panic 边界，保留现有 unsafe 限制 |
| 资源 / 沙箱 / 文件选择 | 尚未接入系统服务 | ResourceManager、应用私有目录原子写入、授予 URI 读写与取消、权限失效 |
| HAP 与设备 | 无候选、无安装记录 | 工具链补齐后先完成最小原生链接，再进入统一设备验证 |

第三方 X11、Wayland 和 ALSA 仍留在上述基线依赖树中，不能把本项目桌面依赖移除解读为 OHOS 可用。无新增外部依赖，Cargo.lock 未改。

## Phase 1 纯 Rust 架构解耦与开发环境（2026-12-31）

按“不采用 `ohos-rs/winit-ohos`，在 `wolf-render` 解耦 `winit`、在 `wolf-audio` 抽离 `cpal`、Phase 2 自建薄 ArkTS/`OH_NativeXComponent` 宿主并锁定 `wgpu` GLES/EGL”路线完成 Wave 0.1/0.3 与 Wave 1 全部代码解耦与校验：

- **开发环境（Wave 0）**：已安装 `aarch64-unknown-linux-ohos` 的 `rust-std`（`libstd-*.rlib`）；`tools/env.sh` 补齐非侵入式可选 `DEVECO_HOME`、`DEVECO_SDK_HOME`、`OHOS_SDK_HOME`、`HVIGOR_HOME` 探测与 `cygpath -u` 去重 `PATH` 追加（未安装时不报错、不写死私有路径）。**外部阻塞**：OHOS SDK / NDK / `hvigor` / `hdc` 仍待宿主机安装 DevEco Studio 或 Command Line Tools。
- **`wolf-render` 解耦 `winit`（WO-1.1）**：新增 `raw-window-handle = "0.6.2"`（复用锁文件），将 `winit` 改为可选特性 `winit`（`default = ["winit"]`），为 `all(target_os = "linux", target_env = "ohos")` 锁定 `wgpu` 仅启用 `["wgsl", "gles"]`（无 `vulkan`），`default_backend_order()` 同步返回 `&[wgpu::Backends::GL]`；新增 `new_with_surface_target`、`attach_surface_target`、`resize_surface`、`surface_size` 并在 `#[cfg(feature = "winit")]` 下保留全部既有签名；`#![forbid(unsafe_code)]` 保持不变。
- **`wolf-audio` 抽离 `cpal`（WO-1.2）**：将 `cpal` 改为可选特性 `backend-cpal`（`default = ["backend-cpal"]`），抽象 `AudioOutputStream` / `AudioOutputBackend` trait 与 `Engine::with_backend` 注入入口（保留输出流先于 `mixer` drop 的顺序），关闭 `backend-cpal` 时干净回退 silent null 后端；新增 `custom_output_backend_lifecycle_and_drop_ordering` 回归用例；`#![forbid(unsafe_code)]` 保持不变。
- **`wolf-shell` / `wolf-game` / `wolf-cli` 依赖隔离（WO-1.3）**：因 Rust 2021 忽略 `workspace = true` 上的 `default-features = false`，`wolf-shell` 与 `wolf-game` 改为显式 `path` + `default-features = false`，`wolf-shell` 仅在 `cfg(not(target_env = "ohos"))` 启用 `winit`、`wolf-render/winit` 与 `wolf-audio/backend-cpal`，`wolf-cli` 显式启用 `wolf-audio/backend-cpal`。`wolf-shell` 内 `app`、`gamepad`、`window_polish` 及 `macos::DesktopCommand` 均在 OHOS 下门控，保留 `platform/harmony.rs` 拒绝桌面路径防线，`main.rs` 非桌面分支显式返回 Phase 2 未接入错误；`input.rs` 保留 `DesktopInputMode` 与无 `winit` 的 `latch_escape_cancel()`，`recovery.rs` 改调 `renderer.surface_size()`。
- **依赖清零实测与 `wayland-sys` 归因**：原先 8 项阻塞依赖中的 **7 项（`alsa`、`alsa-sys`、`cpal`、`wayland-client`、`winit`、`x11-dl`、`x11rb`）与 4 项桌面后端（`rfd`、`gilrs`、`gilrs-core`、`libudev-sys`）已全部从 OHOS 依赖树清零**。唯一保留的 `wayland-sys 0.31.11` 来自上游 `wgpu-hal 30.0.1` 的 `cfg(unix)` + `gles` 固定 `dlopen`-only 依赖（与已发布的 `aarch64-linux-android` 依赖树完全一致，无链接期 `libwayland` 依赖）。`platforms/harmony/probe.py` 与 `tools/test_ohos_platform.py` 已加严校验：仅当 `wayland-sys` 唯一直接父节点为 `wgpu-hal` 时放行，否则阻断。
- **实测结果**：
  - `cargo check --target aarch64-unknown-linux-ohos -p wolf-render --no-default-features`：PASS（0 警告）
  - `cargo check --target aarch64-unknown-linux-ohos -p wolf-audio --no-default-features`：PASS（0 警告）
  - `cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib`：PASS（5 条 Phase 2 接线前预期的 `dead_code` 警告）
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo check -p wolf-render --no-default-features`、`cargo test -q -p wolf-audio --no-default-features`（55+65）、离线 `cargo test -q --workspace`（2,234 passed / 0 failed）、`aarch64-apple-ios` check、`bash tools/build-shell-android.sh --check-only`：全部 PASS
  - `bash tools/build-shell-ohos.sh --check-only`：`rust-std present`、`dependency check passed (no desktop/winit/cpal crates; wgpu-hal present for Phase 2 GLES host)`，仅剩外部 `BLOCKED OHOS SDK` 与 `BLOCKED hvigor/hvigorw`（预期退出 1）
  - `test_build_shell_ohos.py` 9/9 OK、`test_ohos_platform.py` 5/5 OK、`tools` 177 tests OK（1 既有 Windows 权限语义 skip）、`tools/package` 236 tests OK、`release_audit.py --repo-scan` `REPO_AUDIT_OK leaks=0`
  - `Cargo.lock` 仅新增 2 条工作区内部边（`wolf-cli -> wolf-audio`、`wolf-render -> raw-window-handle`），零新外部 crate、零版本升级；`work/Data/Save/System.sav` 哈希不变（`aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`）。

## Phase 3 完整游戏接入、沙盒存档、资产打包与图标修正（2026-12-31）

在 Phase 2（`d42a377`）已通过 HarmonyOS 7.0 虚拟机 GLES 首帧、双横屏锁、安全区避让、触控对齐、`OHAudio` 440Hz 发声及前后台切换验证的基础上，已完成完整可玩闭环的源码实现与带数据未签名 `.hap` 打包，当前进入**可玩实机验收状态**：

- **图标修正与 `.gitignore`**：以 `platforms/ios/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png` 为唯一源图生成 512×512 不透明 RGB PNG（`app_icon.png` / `icon.png` / `startIcon.png`，零透明通道），并在 `tools/test_ohos_platform.py` 新增 PNG 契约校验；`.gitignore` 新增 `/platforms/harmony/entry/src/main/resources/rawfile/`。
- **`AudioBridge` 后端注入与 `HarmonySandbox` 路径契约**：`AudioBridge::new_with_pack_source_and_backend` 复用 `Engine::with_backend`（既有五端默认 `None` 零改动）；`platform/harmony.rs` 新增 `HarmonySandbox` 与 `register_sandbox`，`platform/paths.rs` 仅在显式提供合法沙盒绝对路径且位于 `files_dir` 内时解析为 `SaveLocation::Sandbox`，无沙盒或出现越界/`..` 时继续拒绝解析并保持拒绝桌面 `HOME`/`XDG_*` 回退；`CurrentPlatform::runtime_paths` 已转发至 `ActivePlatform`。
- **共享无 `winit` 移动端触控状态机**：抽离 `crates/wolf-shell/src/mobile_touch.rs`（`MobileTouchController` + `ShellInput` + `TouchTarget` + `TouchRipple` + `panel_point` + `allow_double_tap_back_in_context`），桌面/Android/iOS (`app.rs`) 与 OHOS (`ohos/lifecycle.rs`) 共享同一套 QuickDock、边缘滑、标题/存档滑动预选、4 页翻页、Backlog 拖拽与双击返回逻辑；清理全部既有 5 条 OHOS `dead_code` 警告。
- **OHOS 原生桥接与打包流水线**：
  - `ohos/vsync.rs`（`libnative_vsync.so`）：`ptr::null_mut()` 回调零堆分配无 UAF，60 Hz 逻辑限频（适配 90/120 Hz 屏幕）+ 100 ms 看门狗/16 ms 定时器回退。
  - `ohos/staging.rs`（`librawfile.z.so`）：后台线程流式 64 KiB + `.staging.tmp` 原子替换，`Save/*` 强制 `preserve_if_exists = true`，完成后原子写 `<filesDir>/data/.staging_stamp`；打包端 `platforms/harmony/build_unsigned_hap.py` 使用无前导点的 `_wolf_stamp.txt`（实测规避 `hvigor` 资源编译器静默丢弃 `rawfile/` 下 dotfile）并内置 HAP ZIP 完整性断言。
  - `session.rs` 开放 OHOS 的 `PendingSafAction` 分支，ArkTS `Index.ets` 移除调试浮层与测试音按钮，改为加载进度页与 `DocumentViewPicker` 64 KiB 流式导入导出桥接。
- **自动化验证与产物**：
  - 带游戏数据未签名 HAP：`platforms/harmony/entry/build/default/outputs/default/entry-default-unsigned.hap`（`197,678,729` B，SHA-256 `1069d8af7f1ee1505edf6b7a5e5072d54d0328334840d341846eccfdc35ab37a`；内含 1,379 个游戏文件 / 178.90 MiB + `_wolf_manifest.txt` + `_wolf_stamp.txt`，仅 `Save/System.sav`，无 `SaveData*.sav`）；`libwolf_shell.so` `NeededLibraries` 仅 8 个 OHOS 系统库（含 `libnative_vsync.so` / `librawfile.z.so`），`.init_array`（`SHF_GNU_RETAIN`）完整保留。
  - 门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib --offline --frozen`（**0 error / 0 warning**）、`cargo check --target aarch64-apple-ios -p wolf-shell --lib --offline --frozen`、`bash tools/build-shell-android.sh --check-only`、`bash tools/build-shell-ohos.sh --check-only`（全部 6 个原生头文件通过）、`wolf-audio --no-default-features`（120 passed）、离线 `--workspace`（2,258 passed / 0 failed）、`test_build_shell_ohos.py` + `test_ohos_platform.py`（15/15 OK）、`release_audit.py --repo-scan`（`leaks=0`）全绿；`work/Data/Save/System.sav` 哈希不变。
- **待人工实机验收**：在 HarmonyOS 7.0 虚拟机安装带数据的 `entry-default-unsigned.hap` 验证图标、标题画面/字体/BGM/音效、滑动预选与 4 页存档翻页、存档读写与导入导出、前后台切换。

## 后续演进：M18 多平台加固、M19 HarmonyOS 闭环与单机六端闭环

- **M18 多平台加固（`266abeb` / `d4f8fe1`）**：完成跨平台 P1 加固与 OHOS 裁剪 `media.pak` HAP 支持（`WO-021`），随后完成 `WO-M18-P2-HARDENING-CI-FIX` 的 P2 加固与 Linux CI 测试修复（含 `959be04` 修正 macOS 窗口标题 FPS 测试格式）。
- **M19 HarmonyOS 正式宿主与 `release-dist` 闭环（`45a864b` / `630ef6e`，`WO-M19`）**：
  - 支持 `--profile release-dist`（映射至 `hvigor` `buildMode=release`），规范归档至 `dist/<version>/ohos/ImoutoLife-<version>-shell-ohos-arm64-full-unsigned.hap`。
  - 接入音频中断无锁原子状态机（`on_interrupt` + `request_resume_after_interruption`）、`notifyMemoryLevel` 内存分级回调、`onBackPress` 返回键路由及 `OH_NativeVSync_SetExpectedFrameRateRange` 帧率区间请求。
  - 接入 `tools/release_audit.py`（`--platform ohos-shell` / `--ohos-hap`）、`tools/package/artifact_verify.py`（`verify_ohos_hap`）与 `.github/workflows/ci.yml` 的 `ohos-check` 门禁。
- **单机六端闭环（`caac6d4` ~ `a65a12a`）**：补齐 Linux Actions -> Docker AppImage（`tools/package-shell-linux-ci.sh`、`tools/package/linux_actions.py`、`tools/package/linux-packager/`）与 macOS Actions -> 未签名 `.app.zip`（`tools/package-shell-macos-ci.sh`、`tools/package/macos_actions.py`）两条自动化链路，并将 `tools/package_tui.py` 模块化拆分为 `tools/package/tui/`（10 个模块）及 `tools/package/test_tui_six.py`，形成 Windows / Android / iOS / Linux / macOS / HarmonyOS 单机六端统一打包闭环。
- **发版状态说明**：上述提交位于 `0.2.0` 开发主干（`master`）；GitHub Releases 最新已发布版本仍为 `v0.1.5`，`v0.2.0` 尚未发布。

## M15 与 M16 复核收尾

M15 初轮独立复核发现两个 P2：实体鼠标接管后残留虚拟按钮，以及 Linux 打包与审计的可信程序路径不一致。路径选择现统一处理环境变量及显式参数，失效路径在打包前停止。输入第一轮修复又暴露相邻点击坐标覆盖，后续使用最多 16 项的有界交接队列，每次点击保留独立按钮及坐标、同键之间插入释放帧，失焦清空。原线程独立验证短按、持续按住及三次同键点击，全部关闭；普通同帧合并行为不变，交接积压可增加等待帧数。

M16 补充复核关闭被忽略的输入污染延迟样本、版本字段中的标识符进入场景 JSON 两项 P2。事件在映射、归属及目标检查后才提交入口时间。Rust 身份、Cargo 版本回退及 Python 报告统一使用数字三段版本和可选 `-rcN`；非法场景报告拒绝并移除。离屏显式限帧完成记 `frames_limit`，默认完成记 `clean_exit`，提前退出优先 `quit_requested`；正常进程分类仍是 `clean_exit`。字体、布局及呈现统计经限定补充复核，未外推到设备显示或真实帧率。

最终报告分别为本地 `work/out/m17-checks/review-m15/final-closeout.md`、`review-m16/closeout.md`、`host/final-handoff.md`。各自限定范围内无尚存确定 P0/P1/P2；这不代表整仓或设备验收结论。

## 开发检查

| 检查 | 最终结果 |
|---|---|
| Rust 离线工作区 | 170 套件，2,174 passed |
| 真实数据模式 shell / render | 31 套件，555 passed，存档前后摘要一致 |
| Python tools | 162 总数，161 passed / 1 既有 Windows 权限语义 skip |
| Python tools/package | 230 passed |
| 格式 / Clippy / 桌面和 macOS 全目标 / iOS lib / Android NDK check-only | 通过 |
| 六目标依赖与 OHOS cfg / 迁移函数编译回归 | 5 passed，无跳过 |
| OHOS 探针合成回归 | 8 passed，无跳过 |
| Python 编译 / Shell 语法 / 三端 dry-run / 仓库隐私扫描 | 通过 |
| wolf-cli verify | 64 PASS / 1 既有 dxarchive.header SKIP |
| OHOS 实际开发探针 | 预期退出 1，缺标准库、SDK 及窗口/音频适配 |

集成命令及完整结果在本地 `work/out/m17-checks/integration/`。真实数据检查仅在隔离存档会话运行，`work/Data/Save/` 仍仅有零售 System.sav，SHA-256 为 `aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d`。未测试真实休眠、GPU/音频设备丢失或性能长测。

六个官方 Codex CLI 线程固定 `firten/gpt-6.3-astra` / `xhigh`，禁递归、禁压缩。保守累计：platform 76、host 63、review-m15 73、review-m16 68、input-fix 73；diagnostics-fix 在 11 轮被服务端内容检查拦截，主代理接手，未重试该上下文。平台初轮到 72 轮停止后同线程交接。计数为命令类调用乘二加助手消息，不代表服务端精确轮数；账本仅留本地。

本轮临时编译缓存 `work/out/m17-target` 的删除被自动执行策略拒绝，返回 `blocked by policy`，未重试或绕过。缓存、证据及旧包保留，`du -sh .` 为 18G。未冻结最终候选、未发布。
