# RFC：纯 Rust 引擎壳架构设计（`crates/wolf-shell`）

- **存放路径**：`docs/frontend/rust_shell_rfc.md`
- **状态**：实施中（M0 底座、M1 Windows 闭环、M2a/M2b 桌面全量能力 + `windows-subsystem` + 原生 PE 资源/内嵌 DPI 图标/多屏钳位、`--pack-media`、M3 Android 全量运行时 + 自适应图标 + AudioFocus 避让 + GLES3 `VIEW_FORMATS` 兼容修复 + `package-shell-android.sh` + `tools/bench-shell.py` 自动化基准均已落地，零新增 `Cargo.lock` 外依赖；`wolf-gdext` 与 `godot/` 零回归并行共存；下一步为 Gradle 真机 APK 打包与实机对照）
- **基线版本**：`v0.1.5` 正式发版线 `3c9af31`（Godot 4.7.2 + GDExtension 三端壳出货线）
- **阶段实测（2026-12-25）**：
  - **Windows 单可执行文件（`release-dist --features windows-subsystem`）**：`wolf-shell.exe` = **10,048,000 B（9.58 MiB / 10.05 MB）**（优于 10–15 MB 目标，较 `v0.1.5` Windows `Imouto Life.exe` + `wolf_gdext.dll` 合计 43.8 MB 缩减 **~77.1%**；`build.rs` 已嵌入 `RT_ICON`/`RT_GROUP_ICON`、`0x0804 zh-CN` `VS_VERSIONINFO` 与 `PerMonitorV2` 清单，双击无黑框、CLI 参数自动 `AttachConsole`，内嵌 6 档 DPI 标题栏/任务栏图标）。
  - **四后端实跑与零拷贝字体优化（`tools/bench-shell.py` 实测 `work/Data`）**：
    - `default` / `vulkan` / `dx12` / `gl` 四后端全部通过，标题 120 帧均产出逐字节一致的 **541,933 B** 截图（修复 `wolf-render` 在无 `DownlevelFlags::VIEW_FORMATS` 时的 OpenGL / Android GLES3 校验 panic，并新增零拷贝 `FontMetrics::load_slice` 消除启动期 16.88 MiB 字体堆拷贝）；
    - `title_120f`：启动 **42.4 ms**、均帧 **30 µs**（P99 **636 µs**、1% Low **60.00 FPS**、0 尖刺、2 图集页）；`day1_900f`：启动 **45.0 ms**、均帧 **68 µs**（P99 **557 µs**、1% Low **60.00 FPS**、8 图集页）；
    - Windows `WorkingSetSize` 观测：单后端标题稳态 `gl` = **153.0 MiB**、`vulkan` = **158.2 MiB**、`dx12` = **172.7 MiB**；默认多后端探测（同时映射 Vulkan + DX12 驱动 DLL）为 **188.8 MiB**（Day 1 为 **222.8 MiB**），反映 Windows 共享 GPU 驱动 DLL 计入总工作集，后续真机实测需同步区分 Private Working Set 与共享驱动页。
  - **Android `arm64-v8a` 原生库（`release-dist`）**：`libwolf_shell.so` = **9,367,712 B（8.93 MiB / 9.37 MB）**（较 `v0.1.5` Android `libgodot_android.arm64.so` 46.36 MB + `libwolf_gdext.so` 2.47 MB 合计 48.83 MB 缩减 **~80.8%**），`android-shell/` 已补齐 5 档密度 + `mipmap-anydpi-v26` 自适应启动图标（72% 安全区 + `#DCDCDC` 底色）与动态 `IMOUTO_VERSION_NAME`/`IMOUTO_VERSION_CODE`（`>= 106`），已打通双零拷贝 APK `media.pak`、AudioFocus 30 ms 平滑 ducking（0.25×）、移动端优先 `Lolita.ttf` + 按需 `mmap` CJK 回退、SAF 双向传档 JNI、安全区 Insets 避让、返回键 5 分支、非阻塞异步 Staging 与 `tools/package-shell-android.sh`。
- **关联文档**：`GODOT_MIGRATION.md`（已归档至本地 `work/backup/godot-legacy-c98fc04/`）、[`../milestones/M10_PERF_0.1.5.md`](../milestones/M10_PERF_0.1.5.md)、[`../BASELINE.json`](../BASELINE.json)、[`../../PLAYER_GUIDE.md`](../../PLAYER_GUIDE.md)

## 1. 背景与动机

在 `v0.1.0` ~ `v0.1.5` 周期中，Godot 4.7.2 + `wolf-gdext` 作为外壳快速完成了 Windows / Android / iOS 三端交付，并在 `v0.1.5` 中基本榨干了该架构下的性能与包体优化空间（定制裁剪模板、扁平精灵 FFI、`PagedAtlas`、纯 GPU 冻屏、`BLEND_MODE_MUL` 护眼滤镜、772 KB `Lolita.ttf` 子集与静止降帧）。

继续在 Godot 壳上优化的边际收益已明显见顶，剩余开销主要来自宿主框架固有底噪：

- **包体底噪**：即便裁剪 13 个模块并启用 `text_server_fb`，Windows / Android / iOS 引擎模板仍占 40.6 MB / 17.7 MB / 226.6 MB（zip）；桌面打包后 `Imouto Life.exe` 为 41.10 MB + `wolf_gdext.dll` 2.67 MB。
- **常驻内存底噪**：Godot 场景树、渲染服务器与 GDScript 运行时带来难以压低的常驻 RSS 门槛。
- **双边维护成本**：`wolf-gdext` FFI 编解码、Rust/GDScript 两套字体度量对齐、以及 `GameView.gd` 中 8,369 行前端状态机均增加维护与回归成本。

与此同时，核心逻辑已高度集中在纯 Rust workspace：`wolf-format`、`wolf-save`、`wolf-vm`、`wolf-game`、`wolf-audio` 与 `wolf-render` 均独立于 Godot。本仓实测参照 `work/out/dist/Imouto Life-0.1.5-playable.zip` 中已完整编入 `wgpu 30.0.1` + `winit 0.30.13` + `glyphon 0.12.0` + `symphonia 0.6.1` + `cpal 0.18.2` 与全部核心 crate 的 `wolf-cli.exe` 体积为 **13.47 MB**（ZIP 压缩后 **5.50 MB**），证实桌面单可执行文件 **10–15 MB** 的目标具备工程可行性。

> **立项前置闸门**：[`M10_PERF_0.1.5.md`](../milestones/M10_PERF_0.1.5.md) §8 记录当前 PC 端 S3a/S3b 真实 GL 窗口探针与 Android 772 KB 子集 APK 的实机 PSS / TTI 尚未完成采集。在启动 `wolf-shell` 大规模编码前，**必须先在 M0 拿到 `v0.1.5` 真机剖析数据**，将「Godot 宿主底噪」与「`wolf-game` 自身资产缓存 / 图集开销」拆开定量评估，确认投入产出比成立后再放行后续里程碑。

## 2. 目标、内存预算与非目标

### 2.1 目标与分层内存预算

1. **零语义回归**：完整保留 `docs/BASELINE.json` 与六项引擎契约，核心 `wolf-game` / `wolf-vm` / `wolf-format` / `wolf-save` 不因新壳做破坏性修改。
2. **显著降低包体**：桌面端单可执行文件目标 **10–15 MB**（不含游戏数据，取消双进程 `wolf-launcher`）。
3. **分层常驻内存（RSS）预算**：不再沿用单一「40–60 MB」口径，按运行态拆分为可验证的两档目标：
   - **冷启动 / 标题界面稳态**：**50–80 MB**；
   - **S3b 夜间高负载稳态（桌面含 `64 MiB` 资产缓存下限）**：**120–160 MB**。

   各项固定驻留预算与现状硬约束如下：

   | 内存项 | 现状与约束 | RFC v2 改造要求 |
   | --- | --- | --- |
   | `wolf-game::Assets` 图像缓存 | 桌面 **64 MiB** 下限 / Android **128 MiB**；`M10_PERF_0.1.5.md` §3 已实测桌面降到 24 MiB 会使 S3b 从 60 FPS 暴跌至 `3.45–3.47 FPS` | 换壳**不可削减**，维持平台默认值与 `--asset-cache-mb` 覆盖 |
   | `PagedAtlas` 图集缓冲 | 每页 `1024×1024` RGBA8 = **4 MiB**（桌面预算 24 页，按需分配） | 封页/超大页上传 GPU 后调用 `ack_page_uploaded()` 释放 CPU 侧缓冲；`scene_epoch` 推进时回收非固定页；极端 `DeviceLost` / 设备重建时调用 `PagedAtlas::clear_preserving_revision()` 清空页表，下一帧按需从 `Assets` 重新编排上传防黑块 |
   | `wolf-audio` 音频缓冲 | **现行整轨解码 `Vec<f32>` PCM 常驻**：`work/Data/BGM/` 单曲达 `Nine_Jack.mp3`（8.67 MB）、`Luculia.ogg`（7.37 MB）、`none.mp3`（6.96 MB）、`Gentle_Lounge_2.ogg`（6.13 MB）、`karuizawa-birds-1.mp3`（4.32 MB）；一首展开占 **85–120 MB**，BGM+BGS 同播达 **120–180 MB**（反高于 Godot 流式播放） | **M0 必做**：BGM / BGS 改为后台流式解码环形缓冲（单轨 **< 2 MB**）；仅短音效 SE 保留有界 PCM LRU（上限 **64 条 / 24 MiB**） |
   | 字体文件常驻 | Windows `msyhbd.ttc` = **16.88 MB**，Android 懒回退 `NotoSansCJK*.ttc` = **18–35 MB**；现行 `text.rs` 使用 `load_font_data(ttf.to_vec())` 整份堆拷贝 | 桌面与 Android 懒回退系统大字体改为**文件映射（mmap）**，禁止整份 `Vec<u8>` 堆拷贝 |
   | `wgpu` 驱动与帧缓冲底噪 | Swapchain + `1024×576` 逻辑帧 + 冻屏纹理 + `glyphon` 图集（约 **25–50 MB**） | 保持无多余离屏副本与单一 `wgpu` 实例 |

4. **消除双边状态同步，保留轻量测宽边界**：去掉 GDExtension FFI 序列化与 GDScript 状态机同步；**保持 `wolf-game::FontMetrics`（基于 `ttf-parser` 提取紧凑 `(u32, u16)` 字宽表后立即释放原字节）的零渲染依赖边界**，不让 `wolf-game` 反向依赖 `fontdb` / `cosmic-text`，由 `wolf-shell` 保证渲染与测宽加载同一主字体并在懒回退后同步刷新。
5. **并行共存与平滑过渡**：在 `v0.2.0` 桌面 + Android 实测全面超越 `v0.1.5` 之前，`wolf-gdext` 与 `godot/` 保持完整可构建，不删除、不破坏。

### 2.2 非目标与过渡期冻结策略

- **不扩展原版玩法或存档格式**：保持与原版 WOLF RPG Editor 存档双向兼容。
- **不在第一阶段强推 iOS 纯 Rust 壳**：前期保留 `v0.1.5` Godot 版作为 iOS 稳定出货线，待桌面与 Android 跑通后再评估 iOS 投入产出比。**过渡期内 `v0.1.5` iOS 进入仅修严重缺陷的维护冻结态（bugfix-only），不回移新前端特性**，避免双壳长期双倍维护。
- **不引入重型游戏引擎或大型 GUI 框架**：避免把 Godot 的复杂度换成另一套重型框架的复杂度。

## 3. 架构总览、Crate 边界与工程治理

```mermaid
flowchart TB
    subgraph Core["纯 Rust 核心层（现有 Workspace）"]
        WF["wolf-format"]
        WS["wolf-save"]
        WVM["wolf-vm"]
        WG["wolf-game (PagedAtlas / Assets::read_raw / FontMetrics)"]
        WF --> WG
        WS --> WG
        WVM --> WG
    end

    subgraph Runtime["渲染与音频后端（重构增强现有 Crate）"]
        WR["wolf-render (wgpu 30 / glyphon 0.12 / 多页图集 / 4混合 / Z分层 / 2D SDF / Device-Surface解耦)"]
        WA["wolf-audio (symphonia 0.6 / cpal 0.18 / 字节源接口 / 流式BGM+BGS / SE LRU)"]
    end

    subgraph Shell["新增宿主壳：crates/wolf-shell"]
        LOOP["AppLoop & BenchDriver (winit 0.30 / 60Hz / 180帧静止降帧 / 基准CLI)"]
        INPUT["InputRouter (键鼠锁存 / 触控手势 / gilrs手柄 / 15s孤儿触点自愈)"]
        UI["OverlayUI & SaveTransfer (6浮层 / AP与存档控件 / ZIP+单sav传档 / _bg_resume)"]
        PLAT["PlatformBridge (窗口记忆 / DPI图标 / Android AAssetManager+Staging+SAF+AudioFocus / 脱敏黑匣子)"]
    end

    WG --> WR
    WG --> WA
    LOOP --> WG
    LOOP --> WR
    LOOP --> WA
    INPUT --> LOOP
    UI --> WR
    PLAT --> LOOP
```

### 3.1 必须坚守的红线与契约

1. **六项引擎契约**：`mouse_consumed_bits`、`CE279 v90` 突袭 HUD 清理、`Opcode 122 0xFF00`、`CP932 veto (U+FF64)`、Balloon `19500..=19503` / `TextQuadKey`、移动端竖/横屏锁定（对齐 `orientation=4`）。
2. **数据与发包契约**：继续采用单包真无损 `media.pak`（`T=0`），不拆 `-slim` 包；发布数据仅由白名单流程生成（`Save/` 仅保留零售 `System.sav`）。
3. **桌面交互契约**：非触控桌面选项行高保持 `27.0 px`（`crates/wolf-game/src/choice.rs`）。
4. **`wolf-render` 与 `wolf-game` 隔离原则**：`wolf-render` 保持 `#![forbid(unsafe_code)]` 与字面依赖版本锁，不让 `wgpu` / `winit` API 变动泄漏到 `wolf-game`；若后续为局部上传优化在 `PagedAtlas` 增加只读脏行带信息，须保持向后兼容，不破坏 `wolf-gdext` 与核心语义。

### 3.2 与 `wolf-cli play`、`wolf-launcher` 的关系

- **`wolf-cli play`（1,475 行）**：定位为开发/离线诊断、目录式 Mod（`--mod`）与 `--translation` 试验及取证路径，不与玩家发行壳混杂参数面。后续可按需抽离共享的键码表或无状态辅助函数，避免两套代码并行腐化。
- **`wolf-launcher`**：当初仅用于为控制台程序 `wolf-cli.exe` 隐藏黑框（`CREATE_NO_WINDOW`）。Windows 端 `wolf-shell` 直接采用 `#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]` 编译为单 GUI 可执行文件 `Imouto Life.exe`，不再经过启动器二次拉起子进程；`wolf-launcher` 随 legacy playable 路径一并退场。

### 3.3 新增外部依赖与离线缓存治理

按 `AGENTS.md` §5 约定，引入以下外部 crate 须逐项审批，并在动工前完成 License 核查、包体增量评估与本机离线 Cargo 缓存预备：

| Crate | 用途 | 平台范围 | 备注 |
| --- | --- | --- | --- |
| `gilrs` | 手柄事件与轴键输入 | 桌面 | 需核查特征裁剪与离线缓存 |
| `rfd` | 系统原生文件选择/保存对话框 | 桌面 | 替代 Godot `FileDialog` |
| `memmap2` | 大字体零拷贝文件映射（`msyhbd.ttc` / Android 系统 CJK TTC） | 全端 | `Cargo.lock` 中 `fontdb 0.23` 已间接引入；在 `wolf-shell` 中封装 `Arc<MmapFont(memmap2::Mmap)>`，经 `fontdb::Source::Binary(Arc<dyn AsRef<[u8]> + Send + Sync>)` 传给 `wolf-render`，将 `unsafe` 隔离在 `wolf-shell` 极薄包装层内，不破坏 `wolf-render` 的 `#![forbid(unsafe_code)]` |
| `zip` | 存档 ZIP 整包导入导出 | 全端 | 关闭不需要的压缩后端以控体积 |
| `android-activity` / `jni` / `ndk` | `GameActivity`、`AAssetManager`、SAF/Insets/AudioFocus 桥接 | Android | `Cargo.lock` 中 `winit`/`cpal` 已含相关底层版本，须严格对齐 |
| `oboe`（待决策） | 兼容 Android API 24–25 音频输出 | Android（可选） | 若采用，会引入 C++ 构建与 `libc++_shared.so`；见 §4.4 |

## 4. 各子系统技术选型与代码级改造清单

### 4.1 窗口、主循环与基准驱动（`winit 0.30.13`）

- **选型**：沿用 `wolf-render` 与 `wolf-cli` 已锁定的 `winit = "0.30.13"`（`ApplicationHandler` 模式）。
- **帧调度与静止降帧**：
  - 逻辑固定 60 Hz 步进（`Game::frame()`），渲染按需提交；保留 `F5` / `W` 切换 `High (60)` / `Med (30)` / `Low (15)` 显示档位与 `F8` 标题栏 FPS 信息。
  - **静止降帧（Idle Throttle）**：完整继承 `v0.1.5` 语义与覆盖优先级——命令行 `--idle-throttle` / `--no-idle-throttle` > 环境变量 `WOLF_IDLE_THROTTLE` > `user://frontend.cfg` > 平台默认（桌面默认关、移动端默认开）；连续 180 帧无输入且 `Game::can_idle_throttle()` 为真时通过 `ControlFlow::WaitUntil` 拉长唤醒间隔，任意输入到达立即唤醒。
- **输入边沿与窗口管理**：
  - 实现帧间点击锁存（防止两个物理帧之间完成的快速按下+松开丢失边沿）；失焦/切后台时清空按键、鼠标、滚轮、触点与手柄保持状态。
  - 桌面端显式记录非最小化/非最大化状态下的窗口外框坐标与监视器标识，规避 Windows DWM 隐形边框偏移与负坐标副屏错位；保留 `F4` 阶梯缩放循环、`F11` 无边框全屏及恢复、以及 Windows DPI 感知标题栏图标（`ICON_SMALL`，对齐 `wolf-gdext::set_titlebar_icon`）。
- **基准与自动化驱动协议**：内置对齐 `v0.1.5` 的命令行参数面（`--entry`、`--auto-new-game`、`--frames`、`--capture`、`--log-perf` 含超 16 ms 的 `perf-spike` 拆分明细、`--asset-cache-mb`、`--touch-mode`），确保 `ImoutoBench` 与自动化回归测试无缝迁移。

### 4.2 GPU 渲染（`crates/wolf-render`，`wgpu 30.0.1`）

现有 `wolf-render` 仅支持单张纹理图集、单一 `ALPHA_BLENDING` 管线与固定三段绘制顺序，需要完成以下 5 项实质性改造：

1. **多页 `PagedAtlas` 纹理池与上传策略**：
   - 将单图集槽位扩展为固定上限页池（桌面默认 24 页，对齐 `wolf-game::paged_atlas` 的 `PAGE_SIZE = 1024`、`PINNED_MAX_DIM = 256`、`1024×512` / `1024×1024` 两档固定纹理策略）。
   - **现状澄清**：当前 `PagedAtlas` 仅提供 `page_content_size()` 包围盒，**尚无脏矩形追踪**。M1 优先沿用 `0.1.5` 的 `1024×512` / `1024×1024` 档位上传（必要时再扩展水平行带 `width=1024, y0..y1`——单行 `1024 × 4 = 4096 B` 天然满足 `wgpu::Queue::write_texture` 的 256 字节行对齐要求）；按 `total_revision` O(1) 早退，切图/回标题/读档按 `scene_epoch` 回收非固定页，封页/超大页上传后调用 `ack_page_uploaded()` 释放 CPU 像素缓冲。
2. **4 种精灵混合模式（`Normal / Add / Sub / Mul`）**：
   - 扩展 `SpriteInstance` / 批次描述，补齐 4 条渲染管线并按 `(page_id, blend)` 保序合批。
   - **严格对齐 WOLF 手册规则**：`blend == 3`（乘法混合）强制忽略图片透明度（`alpha = 1.0`），与 `GameView.gd::_BlendBatch` 行为一致。
3. **Z 轴交错绘制、Pass 分层与原生 DPI 浮层决议**：
   - 打破 `renderer.rs` 现行「全部 Sprite → 全部 Text → 全部 Overlay」的固定单段顺序，支持按 `z` 值分段交错提交 Sprite、Text 与游戏内引擎控件（AP 体力槽、存档提示栏、游戏内返回按钮 / 标题传档按钮），避免高 Z 选择框、模态弹窗和 Backlog 背景被低 Z 文字穿透。
   - **复用现有纯 GPU `Renderer::freeze()`**：`renderer.rs` 已实现基于 `copy_texture_to_texture` 的纯 GPU 冻屏，**无需再造第二套离屏渲染管线**；只需把每帧渲染显式划为四个阶段（同时注明 `161/162` 冻屏过渡在正式 5 张注册图不可达，保持现有能力即可）：
     1. **游戏逻辑层 Pass**（`1024×576` `Rgba8Unorm` 离屏 `self.frame`）：`freeze()` 在此 Pass 结束后触发，自动排除护眼滤镜、触控反馈与 `QuickDock` 浮层；
     2. **护眼 / 夜间滤镜 Pass**：独立全屏 quad，使用 `wgpu::BlendState` 乘法混合（`Src * Dst`，暖纸 `(0.96, 0.92, 0.84)` / 暗夜 `(0.78, 0.76, 0.72)`），等价于 Godot `BLEND_MODE_MUL`，零屏幕回拷；
     3. **Blit Pass**：按整数或等比缩放输出至 swapchain；
     4. **外壳浮层 UI Pass（物理原生分辨率 / HiDPI）**：在 Blit 之后直接按 swapchain 原生分辨率栅格化 6 个外壳浮层与 UI 文字，对齐 Godot `canvas_items` + `allow_hidpi=true` 的清晰度。游戏内 WOLF 文本默认仍绘于 `1024×576` 以对齐 `m14_visual_regression` 像素门禁，并保留原生 DPI 对话文字扩展位。
4. **`Device` 与 `Surface` 生命周期解耦及极端 `DeviceLost` 兜底**：
   - 现行 `Renderer` 既不保存 `wgpu::Instance` 也不保存 `wgpu::Adapter`，无法支持 Android 切后台仅重建 `Surface`。须持久化持有 `Instance` / `Adapter`，并拆分 `detach_surface()` / `attach_surface(window)`，使 Android `Suspended` / `Resumed` 保留 `Device`、管线与已上传图集纹理，只重建 `Surface` 并补交一帧重绘。
   - **极端 `DeviceLost` / 设备重置兜底**：常规切后台仅重建 `Surface` 时 GPU 纹理保留；若低端机驱动触发 `DeviceLost` / 完整设备重建导致已通过 `ack_page_uploaded()` 释放 CPU 缓冲的纹理失效，在设备重建回调中调用 `PagedAtlas::clear_preserving_revision()` 清空全量图集页表（含固定页）并递增 revision，下一帧按需从 `Assets` 重新编排上传，避免黑块。
5. **2D SDF 矢量与 Scissor 原语**：
   - 新增圆角矩形、描边与圆形涟漪的轻量 2D SDF 着色器管线及整数 `set_scissor_rect` 裁剪支持，用于 `QuickSettingsPanel`、`BacklogOverlay`（滚动裁剪）、`QuickDock`、`TouchFeedback`、`GamepadCursorOverlay`、模态框与 AP 体力槽。

### 4.3 文字排版与字体加载（`glyphon 0.12.0` / `cosmic-text 0.19`）

- **选型与边界**：直接复用 `wolf-render::text`（`glyphon 0.12.0`、`cosmic-text 0.19`、`swash`、`fontdb 0.23.0`）。继续保留 `wolf-game::FontMetrics`（`ttf-parser` 提取紧凑字宽表并即刻丢弃原字体字节），不让 `wolf-game` 依赖 `fontdb` / `cosmic-text`；由 `wolf-shell` 保证渲染器与测宽器加载同一主字体并在懒回退后同步刷新。
- **桌面端**：优先 `Microsoft YaHei UI Bold`（`msyhbd.ttc`，16.88 MB），改用**文件映射（mmap）**读取，避免 `load_font_data(ttf.to_vec())` 造成 17 MB 堆拷贝；落地方式为利用 `fontdb 0.23` 原生 `Source::Binary(Arc<dyn AsRef<[u8]> + Send + Sync>)`，由 `wolf-shell` 侧封装 `Arc<MmapFont(memmap2::Mmap)>` 传入 `wolf-render`，既零堆拷贝又把 `unsafe` 严格隔离在 `wolf-shell` 内。不挂全局符号回退链，避免整体行高/基线漂移（`GODOT_MIGRATION.md` 已验证全局挂 `seguisym.ttf` 会令 MAE 从 0.368 恶化至 3.11）。
- **Android 端**：
  - 启动期**仅加载随包 772 KB `Lolita.ttf`**，绝不预加载 18–35 MB 系统 `NotoSansCJK*.ttc`。
  - **明确合成粗体缺口与三选一方案**：`v0.1.5` 依赖 Godot/FreeType 的 `variation_embolden = 0.22` 生成零拷贝粗体，而 `cosmic-text 0.19` / `swash` 无等价参数——单一常规字重 `Lolita.ttf` 传 `Weight(700)` 会静默画成常规体，且偏移重影会与 WOLF `\E` 黑边描边冲突。M3 前须在以下三案中定型：
    - 方案 A：在 `swash` 字形位图掩码阶段对 bold 项做 1 px 轻量水平膨胀；
    - 方案 B：Android 端统一接受单字重常规显示；
    - 方案 C：单独随包裁剪轻量粗体子集（控制体积增量）。
  - **懒回退内存红线**：仅当 `missing_glyphs()` 检出子集缺字时按需加载 `/system/fonts/NotoSansCJK*.ttc`，且**必须走 mmap**——同样经 `wolf-shell` 侧 `Arc<MmapFont(memmap2::Mmap)>` + `fontdb::Source::Binary(Arc<dyn AsRef<[u8]> + Send + Sync>)` 传入 `wolf-render`（保持 `wolf-render` `#![forbid(unsafe_code)]`），避免触发瞬间常驻 18–35 MB 堆内存。

### 4.4 音频管线（`crates/wolf-audio`，`symphonia 0.6.1` + `cpal 0.18.2`）

现行 `wolf-audio` 仅面向松散磁盘文件、整轨 PCM 解码，且未暴露暂停/恢复、音效缓存与 `pitch`，必须做四项核心重构：

1. **接入 `media.pak` 统一字节源**：解除 `Engine::resolve()` / `load()` 对磁盘松散文件的硬绑定，改为接受字节读取回调以对接 `Game::read_media_bytes`（保持 `overlay > 松散文件 > media.pak` 优先级）；`wolf-shell` 直接消费 `game.sounds`，不调用磁盘绑定的 `Game::enable_audio()`。
2. **BGM / BGS 流式解码（M0 必做）**：将 BGM 与 BGS 从整轨 `Vec<f32>` PCM 改为后台解码线程 + 固定容量环形缓冲（单轨驻留 **< 2 MB**），保留 Vorbis `LOOPSTART` / `LOOPLENGTH` 精确循环、线性淡入淡出与单调递增 `generation` 取消令牌（切场景/读档/切后台取消后丢弃过期任务）。
3. **SE 有界缓存、预热与 `pitch`**：短音效保留 `DecodedAudio` 并补充有界 LRU 缓存（**64 条 / 24 MiB** 上限，消除每次点击重复解码），首帧后分批预热高频 UI SE；在 `Mixer` 重采样步进中补齐 `SoundCmd.pitch` 支持。
4. **生命周期、设备重建与 Android API 24 冲突决策**：
   - 为 `Engine` 的 `cpal::Stream` 补齐 `pause()` / `resume()`，并在流错误或输出设备热插拔时自动重建流（无设备时回退静音后端）。
   - **Android API 24 兼容性硬冲突**：`Cargo.lock` 显示 `cpal 0.18.2` 在 Android 上直接依赖 `ndk`（原生 **AAudio**），**不含 Oboe / OpenSL ES 回退**。AAudio 最低要求 API 26（稳定需 API 27/28+），而 `v0.1.5` APK 基线为 **API 24（Android 7.0+）**。M3 前必须二选一拍板：
     - **方案 A**：引入 `oboe` 兼容 API 24–25（承担 `libc++_shared.so` 与 NDK C++ 构建复杂度）；
     - **方案 B**：依据实际设备分布将 `v0.2.0` Android `minSdk` 提升至 26/28，Android 7.x 老设备维持使用 `v0.1.5`。
   - Android 端通过 Kotlin/JNI 接入 `AudioManager.requestAudioFocus` 与 `ACTION_AUDIO_BECOMING_NOISY`（拔耳机自动暂停）。

### 4.5 浮层 UI、存档交互与输入路由（`crates/wolf-shell`）

#### UI 方案取舍

| 维度 | 方案 A：基于 `wolf-render` 2D SDF 自绘浮层（**推荐**） | 方案 B：引入 `egui-wgpu` + `egui-winit` |
| --- | --- | --- |
| 依赖耦合 | **0 新增渲染依赖**，完全免疫 `wgpu`/`winit` 版本冲突 | 强绑定 `egui` 与 `wgpu 30` / `winit 30` 精确版本 |
| 字体与内存 | 复用 `glyphon` 同一套字体图集，无额外开销 | 独立字体图集与 UI 状态内存 |
| 适用范围 | 契合本游戏固定布局浮层与原生 DPI 合成需求 | 适合复杂开发者调试工具，对玩家壳过重 |

**结论**：采用**方案 A**。但需修正此前“< 1,500 行 Rust”的过低估算——对照 `GameView.gd`（8,369 行 / 275 函数）与 [`PLAYER_GUIDE.md`](../../PLAYER_GUIDE.md)，要对齐 `v0.1.5` 玩家体验，需分模块落地以下完整功能面：

1. **基础浮层与 HUD**：5 行快捷设置面板（护眼色调 / 画面缩放 / 每日自动存档槽 / 窗口记忆或工具栏显隐 / 静止降帧）、`BacklogOverlay`、`QuickDock`、`ModalLayer`、Toast、`TouchFeedback` 与 `GamepadCursorOverlay`。
2. **游戏内扩展控件**：AP 体力槽、存档页警示框、游戏内返回按钮、标题存档页「导入 / 导出」按钮，以及与 CE131 网格命中和 `release_guard` 耦合的槽位防误覆盖确认框。
3. **跨端存档导入导出与自动备份**：支持 ZIP 整包备份（同步移除压缩包缺失槽位）与单 `.sav` 导入（选「系统」或「槽 1–4」）、导入前内存校验、自动备份到同级 `Save-backup-时间戳` 目录，以及导入后「重启游戏」热重载。
4. **切后台强杀恢复（`_bg_resume.sav`）**：退后台写入独立恢复快照，下次回到标题且快照新于正式存档时弹窗询问恢复；正常回前台或手动/自动存档后自动清理。
5. **崩溃黑匣子脱敏日志**：对齐 `CrashFlightRecorder` 协议（`user://flight_recorder.log` 最多 32 条 / 8 KiB 循环缓冲，自动脱敏本机用户名与绝对路径，异常退出下次启动保全 `last_crash_flight.log`）。
6. **完整输入路由**：
   - 键鼠：`WolfKeys` 物理键码 + 实时 `Sys52..56`、`Esc` 6 分支路由、`H` / 鼠标中键纯净看图模式、滚轮语义（选项移光标、CE131 翻页、对话开 Backlog）。
   - 移动端触控：单指轻点、双指轻点右键、0.38 s 长按快进（遇选项自动停）、列表滑动转滚轮、左缘上下半区右滑分别展开状态 / 物品侧边栏、左滑收起、点工具栏外吞噬防穿透、**15 s 孤儿触点超时自愈**、Android 返回键 5 分支。
   - 手柄（试验性）：桌面 `gilrs` / Android `GameActivity`、右摇杆虚拟光标、Android 扳机 `0.45–0.55` 区间 `>150 ms` 防卡死迟滞阈值、`B`/Back `100 ms` 去重、60 s 无输入恢复息屏。

### 4.6 Android 存储、APK 直读与无损覆盖升级

对照 `v0.1.5` Android 实装，纯 Rust 壳在 M3 必须补齐以下三项必选基建：

1. **APK 内直读 `media.pak`（零拷贝 `PackSource`）**：Gradle 配置 `androidResources { noCompress += "pak" }`，通过 NDK `AAssetManager::open_asset_fd` + 偏移 `pread` 实现线程安全（`Send + Sync`）的 `AndroidAssetPackSource`，直接读取 APK 内约 70 MB 的 `media.pak`，避免额外复制占用双倍手机存储。
2. **首次启动异步数据 Staging**：后台线程将 `BasicData/`、`MapData/`、`Lolita.ttf` 与初始零售 `System.sav`（不覆盖已有玩家存档）释放到应用私有目录，前台绘制轻量进度页（仅此模块在 `GameView.gd` 约 400 行）。
3. **无损覆盖升级与目录兼容契约**：
   - 沿用包名 `com.inusuku.imoutolife`、正式 release keystore（证书指纹 `568b54bb…`）与 `versionCode > 105`；
   - 运行目录严格对齐 `v0.1.5` Godot `user://`（即 `Context.getFilesDir()` 下的 `Save/`、`data/`、`frontend.cfg`、`flight_recorder.log`），确保从 `v0.1.5` 覆盖安装零丢档；
   - Windows 端首次启动探测旧 `%APPDATA%\Godot\app_userdata\妹！生活 ～单色～\frontend.cfg`，明确采取一次性迁移或新建策略。

## 5. 三端可行性与平台胶水评估

| 平台 | 可行性 | 渲染 / 音频后端 | 平台胶水与打包方案 | 阶段定位 |
| --- | --- | --- | --- | --- |
| **Windows（amd64）** | **高（首选）** | DX12 / Vulkan + WASAPI | 单 GUI 可执行文件 `Imouto Life.exe`（取消 `wolf-launcher`）；NSIS 与便携 ZIP 脚本；`rfd` 对话框 + `zip` 传档 | **M1–M2 首发** |
| **Linux / macOS** | **高** | Vulkan / Metal + ALSA / CoreAudio | 标准 Cargo 构建，便于开发调试与 CI 回归 | **M2 顺带支持** |
| **Android（arm64-v8a）** | **中（工程量大）** | Vulkan（回退 GLES3）+ AAudio（API 26+）或 `oboe`（API 24+） | `winit` + `android-activity`（`GameActivity`）；极简 Kotlin `MainActivity` 负责安全区 Insets、沉浸式、SAF 存档导入导出与 `AudioFocus`（JNI）；`AAssetManager` 零拷贝读 `media.pak` + 首次异步 Staging + 对齐 `files/Save`；`cargo-ndk` + Gradle 复用正式 release keystore | **M3 移植验证** |
| **iOS（arm64）** | **低 ROI（暂缓）** | Metal + CoreAudio | `winit` iOS 生态较弱，且 `UIDocumentPickerViewController`、`NSFileCoordinator` 与 `AVAudioSession` 均需 `objc2`/Swift 桥接 | **M4 评估；期间 `v0.1.5` 进入 bugfix-only 冻结态** |

## 6. 分阶段落地路线（M0 – M4）

按 `v0.1.5` 实际功能面重估排期（桌面完整版约 **4.5–7 周**，Android 完整版约 **3–5 周**）：

### M0：实机基线闸门与引擎底座重构（1–2 周）
- **前置硬闸门**：`v0.1.5` Godot 三端正式发版并打注解标签；补齐 `M10_PERF_0.1.5.md` §8 的 PC S3a/S3b 真实 GL 探针与 Android 子集 APK 真机 PSS / TTI 基线，确认宿主底噪占比足以支撑投入产出比。
- **产出**：
  - `crates/wolf-render` 升级多页 `PagedAtlas` 纹理池、4 混合模式、Z 分层 / 原生 DPI 浮层 Pass、`Device`/`Surface` 解耦与 2D SDF + Scissor 原语（复用现有 `Renderer::freeze()`）；
  - `crates/wolf-audio` 接入字节源回调（对接 `media.pak`）、完成 BGM/BGS 流式解码、SE LRU 缓存、`pitch` 与 `pause()`/`resume()`；
  - 新建 `crates/wolf-shell` 骨架并接入 workspace，保持 `wolf-gdext` 与 `godot/` 零改动。
- **验收门禁**：隔离离线 `cargo test -q --workspace` 全绿；`wolf-render` 与 `wolf-audio` 新增单测通过；BGM 流式解码单轨驻留 < 2 MB。

### M1：Windows 最小可玩闭环与首次基准对照（1.5–2 周）
- **产出**：跑通 `winit` 主循环 + `wolf-game` 60 Hz 步进 + 多页图集 + `glyphon`（mmap `msyhbd.ttc`）+ 流式音频 + 护眼滤镜 + `ImoutoBench` 命令行驱动；跑通标题、开新档、存读档、回标题、突袭夜与全屏切换。
- **验收门禁**：六项引擎契约、`wolf-cli verify`（PASS 64 / 1 SKIP）与 `m14_visual_regression` 无回归；完成首次 PC `ImoutoBench` 对照（包体、冷启动、冷/热态 RSS、S1–S3b 1% Low 对比 `v0.1.5`）。

### M2：Windows 体验全量对齐与 `v0.2.0-alpha`（2–3 周）
- **M2a（核心体验）**：补齐 6 个自绘浮层、AP 体力槽、存档提示框与防误覆盖确认、`_bg_resume.sav` 强杀恢复、脱敏黑匣子日志、窗口位置记忆、DPI 标题栏图标、全部快捷键（`F2`/`F4`/`F5`/`F8`/`F11`/`H`/`L`/`Esc` 6 分支）与替代 Godot 27 套回归的桌面自动化测试集。
- **M2b（传档、手柄与打包）**：补齐 ZIP / 单 `.sav` 导入导出与自动备份（`rfd` + `zip`）、`gilrs` 试验性手柄导航与虚拟光标、单 exe `Imouto Life.exe` NSIS / 便携 ZIP 打包与 `release_audit`。
- **验收门禁**：桌面端功能与交互对齐 `v0.1.5`；可对外发布 Windows 纯 Rust 壳预览版。

### M3：Android 移植、覆盖升级与真机对照（3–5 周）
- **前置拍板**：确定 Android `minSdk` 音频路线（`oboe` 兼容 API 24 vs 提 `minSdk` 至 26/28）与 `Lolita.ttf` 合成粗体方案（§4.3 A/B/C）。
- **产出**：接入 `android-activity`（`GameActivity`）与极简 Kotlin `MainActivity`（Insets、沉浸式、SAF 传档、AudioFocus）；实现 `AAssetManager` 零拷贝读 `media.pak`、首次异步 Staging、对齐 `files/Save` 目录；迁移全套移动端手势、左缘侧边栏、`QuickDock`（15 s 孤儿触点自愈）、`TouchFeedback` 与 `Lolita.ttf` mmap 懒回退；接通 `cargo-ndk` + Gradle 并复用正式 release keystore。
- **验收门禁**：Android 真机通过 `v0.1.5` → `v0.2.0` 覆盖安装零丢档、退后台/锁屏 `Surface` 重建恢复、系统手势切出返回、SAF 导入导出、拔耳机/音频焦点切换与 Android `ImoutoBench` 实测对照。

### M4：收敛决策（iOS 与 `godot/` 归档）
- 基于 Windows + Android 的 `ImoutoBench` 实测结果做最终决策：若全面胜出，则将 `crates/wolf-shell` 晋升为主出货线，决定是否单开 Swift/Metal 壳覆盖 iOS，或将 `v0.1.5` 冻结为 iOS 长期维护分支并归档 `godot/`。

## 7. 关键风险与缓解策略

| 风险 | 影响 | 缓解策略 |
| --- | --- | --- |
| Android 切后台 / 锁屏后 `wgpu::Surface` 失效黑屏 | 玩家切应用返回后画面卡死 | 在 `Renderer` 持久化 `Instance`/`Adapter`，在 `Resumed`/`Suspended` 保留 `Device` 与图集纹理仅重建 `Surface`，重建后强制全量重绘；若极端低端机触发 `DeviceLost` / 驱动重置，则在重建 `Device` 回调中调用 `PagedAtlas::clear_preserving_revision()` 清空全量页表，由下一帧按需从 `Assets` 重新上传防黑块 |
| BGM / BGS 整轨 PCM 常驻导致内存反弹 | 常驻 RSS 反超 Godot 壳（单曲 85–120 MB） | M0 强制改后台流式解码环形缓冲（单轨 < 2 MB），SE 仅允许 64 条 / 24 MiB LRU |
| Android API 24 基线与 `cpal 0.18.2` AAudio 冲突 | Android 7.x 机型无法启动或无声 | M3 前明确拍板：引入 `oboe`（附 C++ 构建与 `libc++_shared.so`）或将 `v0.2.0` `minSdk` 提至 26/28 |
| Android 懒加载系统 CJK TTC 堆拷贝与粗体缺失 | 遇生僻字瞬增 18–35 MB 内存；UI 粗体失效 | 系统回退 TTC 强制 mmap（守住 `wolf-render` `#![forbid(unsafe_code)]`）；M3 前定型粗体方案（位图膨胀 / 单字重 / 粗体子集） |
| 高分屏与移动端浮层清晰度退化 | 浮层文字与图标较 `v0.1.5` 明显发糊 | 外壳浮层 UI 与 UI 文字置于 Blit 之后的物理原生分辨率 Pass 绘制 |
| Android 覆盖升级目录不对齐导致“丢档” | 升级用户丢失全部进度 | 硬编码对齐 `com.inusuku.imoutolife`、`versionCode > 105`、正式 keystore 与 `files/Save` 目录，并以真机覆盖安装作 M3 硬门禁 |
| `glyphon` 文本基线/字距与原版及 `0.1.5` 存在细微偏移 | 气泡框或选项文字裁切 | 在 M1 阶段直接复用 `m14_visual_regression` 截图与像素 diff 门禁校准 `TextAlign` / `LINE_HEIGHT_FACTOR` |
| Android 旧机型 Vulkan 驱动兼容问题 | 启动崩溃或花屏 | `wgpu` 实例后端按 `VULKAN \| GL` 降级配置，保留设备黑名单回退 GLES3 的开关 |
