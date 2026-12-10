# `Imouto-Life-Monochrome`（`167841a8`）无损差分 v2 验收审查报告 & 10 维度深度优化路线图

- **审查基线**：`67426597` → **`167841a8`**（上传标记 `210142a0`）
- **审查范围**：`lossless_delta_v2_media_compression_workorder.md` 全量落地验收 + 基于最新代码库的 10 维度创造性优化规划
- **硬性边界校验**：严格遵守「不扩充重型存档页（无安卓原生插件 / 无 iOS Open-In 反向导入 / 保持 `use_gradle_build=false`）」「取消 `-slim` 分包、仅分发统一真无损（`T=0`）媒体包」「保留 6 条历史红线合约」。
- **落地状态（2026-12-09）**：本轮已落地 Backlog、移动快捷栏、显示与辅助（护眼/缩放/自动存档槽）、隐藏 UI/长按快进/触控涟漪、`.prev` 存档回退、`media-raw` 多线程解码；其余 P0/P1 仍按本路线图排期。详见文末“落地状态”。

---

## 第一部分：`167841a8` 全面验收审查结果

### 1.1 验收结论：**通过（ACCEPT — 工程实现严谨，且含超出工单预期的关键亮点）**

本次提交完整交付了 `WOLFDLT1` Mode 3 稀疏透明掩码贴片、有界多级差分树（`MAX_DELTA_DEPTH = 3`）、JPG→VP8L 无损重编与 APP1/APP13/COM 元数据剥离、跨目录同尺寸分桶、统一 `standard-lossless` 单轨发布管线，以及 `wolf-lossless-media-v2` 缓存 schema 校验。

**超出原工单预期的一项顶级工程亮点**：
- 团队新增了 **`crates/wolf-game/src/bin/media-raw.rs`**（输出 `WOLFRAW1` + 宽高 + 紧致 RGBA8 原始像素），并在 `tools/package/delta_media.py` 中强制要求存在 JPG 时必须通过 `--raw-decoder` 调用运行时同源的 Rust `image` 解码器。
- **价值**：彻底根除了 Python Pillow（libjpeg-turbo）与 Rust 运行时（`image` / `zune-jpeg`）在 JPEG IDCT 舍入上的 `±1` 偏差，杜绝了打包期自以为 `T=0`、运行期还原出 `±1` 噪点的“伪零误差”隐患。

### 1.2 自动化验证与红线核验清单

| 检查项 | 执行方式 / 依据 | 结果 | 实测摘要 |
| :--- | :--- | :--- | :--- |
| **Shell 语法检查** | `bash -n tools/**/*.sh` | **PASS** | 全部 17 个脚本 0 报错 |
| **Python 字节码编译** | `py_compile tools/**/*.py` | **PASS** | 全部 26 个脚本 0 报错 |
| **`test_lossless_media.py`** | `python3 -m unittest` | **PASS** | 7/7 tests OK（含 JPG 元数据剥离与 VP8L 择优） |
| **`test_delta_media.py`** | `python3 -m unittest` | **PASS** | 8/8 tests OK（含 Mode 3 掩码、`depth <= 3`、`--raw-decoder` 强约束） |
| **`test_android_icons.py`** | `python3 -m unittest` | **PASS** | OK（72% 自适应前景图标生成正常） |
| **`test_run_godot_headless.py`** | `python3 -m unittest` | **PASS** | 3/3 tests OK |
| **`test_release_audit.py`** | `python3 -m unittest` | **PASS** | 4/4 tests OK |
| **红线 1：跟随屏幕旋转** | `godot/project.godot` | **PASS** | `window/handheld/orientation=4` + `SCREEN_SENSOR_LANDSCAPE` 完整保留 |
| **红线 2：鼠标消费位** | `crates/wolf-game/src/game.rs` | **PASS** | `mouse_consumed_bits` 未受破坏 |
| **红线 3：CE279 v90** | `crates/wolf-game/src/raid_cleanup.rs` | **PASS** | 完好 |
| **红线 4：Opcode 122 0xFF00** | `crates/wolf-vm/src/exec.rs` | **PASS** | 完好 |
| **红线 5：CP932 veto U+FF64** | `crates/wolf-format/src/bytes.rs` | **PASS** | 完好 |
| **红线 6：气泡 19500..=19503** | `crates/wolf-game/src/game.rs` | **PASS** | 完好 |
| **构建边界：无 Gradle 插件** | `godot/export_presets.cfg` | **PASS** | `gradle_build/use_gradle_build=false` |

### 1.3 核心代码审计细节

1. **运行时解码与安全护栏（`crates/wolf-game/src/assets.rs`）**
   - `DELTA_MODE_MASKED_PATCH = 3` 与 `MAX_DELTA_DEPTH = 3` 定义清晰；`delta_depths: HashMap<String, u8>` 独立于 LRU 像素缓存持久保存，即使中间帧被淘汰，后续加载仍能准确拦截超深链条（`delta_depth > 3`）。
   - `chain: &mut Vec<String>` 同时登记规范名与别名（`alias_key`），彻底封死大小写/路径别名构成的循环依赖。
   - `blit_masked_rect` 逐字节做 `checked_mul` / `checked_add` 溢出校验，并在写入前先验证每个像素的 `alpha` 严格属于 `{0, 255}`，遇到半透明非法贴片直接拒绝且不缓存。
   - `asset_sources` 溯源检查在多级差分链上同样生效，防止外部松散目录覆盖 packed delta 的底图。
2. **解包安全（`crates/wolf-game/src/bin/media-raw.rs`）**
   - 调用 `wolf_format::media_pack::validate_path` 校验 manifest 路径，并通过 `fs::canonicalize` + `is_within(root, &canonical)` 拦截符号链接越狱，同时用 `MAX_DIMENSION` 限制异常尺寸。
3. **三端打包统一（`tools/package-*.sh`、`tools/inject-ios-data.sh`、`tools/package_tui.py`）**
   - `package-godot.sh` 与 `package-android.sh` 已移除 `--delta` 分支，统一为 `standard-lossless` 单轨。
   - `package-ios.sh` 与 `inject-ios-data.sh` 新增硬校验：要求 `Data/media.pak` 必须存在，且严禁 `Picture / cg / BGM / SE / CharaChip / SystemFile / BalloonBase_CafeLatte` 松散目录混入。
   - `package_tui.py` 校验 `schema: "wolf-lossless-media-v2"`，避免误复用旧版 `0.1.3` staging 缓存。
4. **实测瘦身收益复核（基于 `lossless_delta_v2_media_compression_FIX_REPORT.md` 733 文件全量数据）**
   - 原始媒体（733 文件：671 图 + 62 音频）：`113.00 MB`（`113,002,637 B`）
   - 旧版 `0.1.3` `media.pak`：`82.95 MB`（`82,949,312 B`，`-26.59%`）
   - **新版 `standard-lossless` `media.pak`：`69.89 MB`（`69,887,520 B`，相对原始 `-38.15%`，相对 `0.1.3` 再省 `13.06 MB` / `-15.75%`）**
   - 构成拆解：671 张图已压缩至 **`12.29 MB`**（其中 Mode 3 稀疏掩码仅 113 张就贡献了 80.3% 的差分净省，净省 `8.80 MB`），62 个无损原字节音频占 **`58.62 MB`（83.9%）**——说明**图像无损压缩已基本榨干，下一阶段包体优化必须转向非媒体部分**。

### 1.4 3 项非阻塞 P3 顺手打磨点

1. **`assets.rs:L1261-1288` `blit_masked_rect` 两遍扫描可合并为一遍**：函数进入时 `rgba` 已经是 `base.rgba.clone()` 的独立副本，出错直接丢弃不会污染底图缓存；合并校验与拷贝为单循环，大 CG 解码时缓存局部性更好。
2. **`media-raw.rs` 已改为并行解码（2026-12-09）**：原单线程循环解码 671 张图；现用标准库 `std::thread::scope` 固定 worker 池（≤8）按 manifest 索引取活，冷打包 staging 解码环节可提速 4–8×。
3. **`crates/wolf-gdext/Cargo.toml:L10` 无条件双产物**：`crate-type = ["cdylib", "staticlib"]` 导致 Windows/Android 构建动态库时也同步生成庞大的静态库；后续可按平台拆开（见 2.1 节）。

---

## 第二部分：10 维度创造性深度优化路线图

以下所有方案均基于当前 `167841a8` 代码库实测热点提出，**全部遵守不膨胀存档页、不分 `-slim` 包、不破坏 6 条红线合约的前提**，并按 **ROI（收益/改动成本）** 标注优先级（`P0` 立即可做且收益极高，`P1` 中期高价值，`P2` 进阶探索）。

### 1. 工作流优化（Workflow）

- **[P0] 内容寻址的增量 `media-src` 缓存（Content-Addressed Staging Cache）**
  - **现状痛点**：每次改完脚本或更新单张图，若要重建 `media-src`，`delta_media.py` 需重跑全量 VP8L `method=6` 编码与候选图差分搜索。
  - **方案**：在 `work/out/cache/media-v2/` 中按 `(file_sha256, tool_schema_hash)` 缓存单图 VP8L 结果，并按 `(target_sha256, base_sha256, mode)` 缓存差分结果。只有新增或改动的文件才重新编码与建树，日常增量打包耗时从分钟级降至秒级。
- **[P0] `wolf-gdext` 按平台分离 `cdylib` / `staticlib` 产出 + 本地 Cargo 加速**
  - **现状痛点**：`crates/wolf-gdext/Cargo.toml:L10` 同时声明 `crate-type = ["cdylib", "staticlib"]`，桌面与 Android 端白白多链接一份上百 MB 的静态归档。
  - **方案**：将桌面/Android 构建与 iOS 静态库构建拆分为独立的打包参数（或通过 `cargo rustc --crate-type cdylib` / `staticlib` 按需指定），并配合本地 `huacnlee/cargo` 或 `sccache` + `lld` 链接器，缩短增量编译-进游戏验证闭环。
- **[P1] `package_tui.py` 集成「发版前一键 Preflight 体检」**
  - **方案**：在 TUI 打包入口前增加自动预检阶段，一键串联：`cargo fmt --check` + `release_audit.py` + 5 套 Python 单测 + `bash -n` + 6 条红线静态断言，全绿才允许进入耗时打包，杜绝打完包才发现格式/红线回退。

### 2. 测试流水线时间 / 性能优化（CI & Test Pipeline）

- **[P0] CI 迁移主战场至 `ubuntu-latest` + `Swatinem/rust-cache@v2` + `cargo-nextest`**
  - **现状痛点**：`.github/workflows/ci.yml` 仅在 `windows-latest` 上跑 Rust（GitHub Actions Windows 计费 2×、文件 I/O 慢、`actions/cache@v4` 整包缓存 `target/` 体积膨胀易失效），且 **CI 完全没有跑 5 套 Python 单测和 17 个 Shell 脚本的 `bash -n` 检查**。
  - **方案**：
    1. 将 `fmt`、`clippy`、Rust 离线单测、Python 5 套单测、`bash -n` 拆到并行 `ubuntu-latest` jobs，用 `Swatinem/rust-cache@v2` 替代手写 `target/` 缓存，用 `cargo-nextest` 并行执行测试；
    2. 保留一个轻量的 `windows-latest` job 仅编译并跑 Windows 专属测试（如 `windows_titlebar_icon`），整体 CI 墙钟时间预计缩短 **50%–70%**，同时消除工具脚本在 CI 的测试盲区。
- **[P0] `ios-unsigned.yml` 补齐 Rust 交叉编译缓存**
  - **现状痛点**：`.github/workflows/ios-unsigned.yml` 已经非常聪明地缓存了自定义 Godot iOS 模板，但每次触发仍冷编译 `aarch64-apple-ios` 的 `wolf-gdext`（含 `gdext` 绑定和 `lto = "fat"`）。
  - **方案**：在 `Install Rust iOS target` 后接入 `Swatinem/rust-cache@v2`（key 绑定 `Cargo.lock` 与 `aarch64-apple-ios`），当只改 GDScript/打包配置时，iOS 出包时间可从 ~15–20 分钟压至 ~3–5 分钟。
- **[P1 · 已完成 2026-12-09] `media-raw` 零依赖多线程并行解码**
  - **方案**：在 `crates/wolf-game/src/bin/media-raw.rs` 用 `std::thread::scope` 按 `available_parallelism()` 并行解码 manifest 图像，直接缩短本地打包与集成测试中的素材预处理时间。

### 3. 包体优化（Distribution Package Size — 严格真无损）

671 张图已经压到 `12.29 MB`，`media.pak` 中 `58.62 MB`（83.9%）是无损原字节音频。**继续压缩分发包体的最大红利已不在媒体，而在「字体 + Godot 模板 + 二进制」**：

- **[P0] 静态全量字集分析 + 无损字体子集化（Font Subsetting）**
  - **现状痛点**：移动端（尤其是 iOS 的 `NotoSansCJKsc-Bold.otf`）内嵌完整 CJK 字体通常占 **8–16 MB**，而本作全部脚本、菜单、CG 标题、系统 UI 字符集完全可静态穷举。
  - **方案**：在打包阶段用脚本扫描 `BasicData`、`MapData`、`CommonEvent` 与 `godot/scripts/*.gd` 中所有出现的 Unicode 码位，加上常用 ASCII/数字/全角标点/基础汉字扩展集，使用 `fonttools pyftsubset` 生成**视觉 100% 无损的子集字体**，预计单包直降 **6–12 MB**。
- **[P0] 将 iOS 的 `--aggressive` Godot 模板裁剪全面推广至 Windows & Android**
  - **现状痛点**：`ios-unsigned.yml` 已启用 `build-godot-template.sh --aggressive`，但若桌面与 Android 仍使用官方全量模板，会白白携带 3D 渲染管线、Navigation、3D 物理、XR、WebRTC、Multiplayer 等本项目完全用不到的模块。
  - **方案**：为 Windows 和 Android 固化同等激进的 2D-only 自定义模板（仅保留 Compatibility/GLES3 渲染、2D Canvas、Audio、ZIP/FileAccess、GDExtension），预计单平台安装包再瘦 **15–30 MB**。
- **[P1] Rust 发布二进制微调与依赖审计**
  - **方案**：评估在移动端（Android/iOS）对非计算密集型 crate（如 `wolf-save`、`wolf-format`）使用 `[profile.release-dist.package.*] opt-level = "z"`，保留 `wolf-vm`/`wolf-game` 为 `opt-level = 3`，兼顾体积与帧率；同时检查 `export_presets.cfg` 的 `exclude_filter` 是否漏掉任何测试图标或临时资源。

### 4. 性能优化（Runtime CPU / GPU / Rendering）

- **[P0] 图集脏矩形增量上传（Dirty-Rect Partial Texture Update）**
  - **现状痛点**：`GameView.gd:L3987-4015` 每次 `atlas_len` 递增，都会调用 `wolf.atlas_pixels()` 把整个 `content_size()` 矩形（峰值数十 MB）从 Rust 拷贝进 `PackedByteArray`，再 `Image.create_from_data` + `atlas_texture.update(image)` 整张上传 GPU。切 CG 或连续弹出新 UI 时极易出现明显掉帧尖峰（`perf_upload_us_max`）。
  - **方案**：在 `crates/wolf-game/src/atlas.rs` 维护自上次同步以来的增量矩形列表 `dirty_rects`（仅当发生整页重置 `reset` 时才全量上传），Godot 侧使用 `RenderingServer.texture_2d_update(rid, patch_image, 0)` 或局部区域写入，将常规切图时的 CPU↔GPU 拷贝量从 **数十 MB 降至几十 KB**，卡顿尖峰预计下降 **80%–95%**。
- **[P1] 消除 `WolfGame::frame()` 每帧 `VarDictionary` 堆分配风暴**
  - **现状痛点**：`crates/wolf-gdext/src/lib.rs` 的 `frame()` 每秒 60 次把每个精灵/文本打包成嵌套 `VarDictionary` 传给 GDScript，造成大量临时对象分配与字典哈希查找。
  - **方案**：改为扁平化 **SoA（Structure of Arrays）** 传输——精灵坐标、UV、缩放、颜色打包进连续 `PackedFloat32Array` / `PackedInt32Array`，且增加 `scene_revision` 脏标记：画面无变化时直接返回空增量包，GDScript 直接复用上一帧渲染列表。
- **[P1] 视觉小说静止帧智能跳绘（Smart Idle Redraw）**
  - **现状痛点**：对话等待点击或菜单静止时，`_draw()` 与全屏合成仍在 60Hz 空转。
  - **方案**：当本帧无动画、无打字机推进、无鼠标悬停状态变化且无 Toast 倒计时时，不触发 `queue_redraw()`，并在移动端允许动态降频（例如静止 2 秒后 `Engine.max_fps` 平滑降到 15–20fps，触摸/按键瞬间恢复 60fps），显著降低发热与耗电。

### 5. 性能占用优化（RAM / VRAM / 续航 / 发热）

- **[P0] 《単色》专属红利：纯灰度图 `L8` 单通道存储与独立灰度图集（直砍 75% 图片内存与显存！）**
  - **现状痛点**：本作绝大多数 CG 和背景是严格的黑白漫画灰度图（`R==G==B, A==255`），但目前无论 Rust CPU LRU 缓存（`ImageData.rgba`）还是 GPU 4096² 图集（`FORMAT_RGBA8`）全部按 4 字节/像素存储，75% 的字节是重复冗余。
  - **方案**：
    1. CPU 侧：`ImageData` 支持 `enum PixelFormat { L8, Rgba8 }`，解码时若检测到不透明纯灰度图则压缩为 `L8`（1 B/px），同样 64 MiB（iOS）或 128 MiB（Android）预算能缓存 **4 倍数量的 CG**，大幅减少反复解码与磁盘 I/O；
    2. GPU 侧（进阶）：拆分一张 `FORMAT_L8` 灰度图集 + 极简 3 行 CanvasItem Shader（`COLOR = vec4(tex.rrr, 1.0) * modulate`），**显存峰值同样直降 75%**，彻底远离 iOS Jetsam 内存红线。
- **[P0 · 已完成 2026-12-06] 后台挂起同步释放 GPU 图集纹理**
  - **现状（订正）**：`GameView._trim_memory_caches_for_background()` 已同时执行 `atlas_texture = null`、`atlas_len = -1`、`atlas_pixel_size = Vector2i.ZERO`，并在 `NOTIFICATION_APPLICATION_PAUSED` 调用；切回前台由 `_sync_atlas()` 懒重建。原路线图“仍常驻显存”一项已过时。
- **[P1] 音频缓存从“按条数限流”升级为“按字节预算限流”**
  - **现状痛点**：`GameView.gd:L480` 固定 `AUDIO_CACHE_LIMIT := 64`，若连续播放多首 5–10 MB 的高码率 OGG BGM，64 条上限形同虚设，音频内存轻松突破百 MB。
  - **方案**：新增 `AUDIO_CACHE_MAX_BYTES`（桌面 48 MB / Android 24 MB / iOS 16 MB），优先淘汰非当前播放的大体积 BGM，保留 `< 64 KiB` 的高频 UI 音效常驻，兼顾低延迟与内存可控。

### 6. 安装后占用优化（Installed On-Disk Footprint）

- **[P0] Android 彻底消除 `user://data/` 散文件双份占用**
  - **现状亮点与剩余空间**：`GameView.gd:L4401` 已经实现了 `media_pak_in_apk`，成功避免把 70 MB 的 `media.pak` 复制到 `user://data/`！但 `BasicData/`、`MapData/` 等非媒体散文件仍会在首次启动时解压拷贝到 `user://data/`，既占双份存储又拖慢首次开屏。
  - **方案**：将只读的 `BasicData/` 与 `MapData/` 在 Android 端也通过 `FileAccess` 虚拟读取层（与 `media.pak` 同源思路）直接从 APK 内读取，`user://` 下仅保留极小的 `Save/` 目录，实现 **Android 安装后额外数据占用趋近于 0 MB，且首次启动零解压等待**。
- **[P1] Android APK 内 `media.pak.blob` 确保 `STORE`（0 压缩）对齐存储**
  - **方案**：由于 `media.pak` 内部已是不可再压的 VP8L/OGG/zstd 数据，在打包 APK 时确保其以未压缩（`STORE`）+ 4KB 页对齐方式存入 ZIP，既避免 Android 系统解压/读取时的无意义 CPU 消耗，又便于直接随机寻址。
- **[P1] Windows 安装后目录瘦身**
  - **方案**：确认 Windows 发行目录中绝不包含 `.pdb`、测试脚本或重复图标；同时可把静态只读的 `BasicData/` 与 `MapData/` 打入轻量只读 zstd 包（或 Godot PCK），减少 Windows 安装展开后的几百个零碎小文件带来的 NTFS 簇浪费（Cluster Slack）与杀毒软件扫描卡顿。

### 7. 游戏稳定性优化（Stability & Save Safety）

- **[P0 · 已完成 2026-12-09] 存档三段式防损坏 + 滚动 `.prev` 自动回退**
  - **现状**：已有 `replace_file_atomic`，但对单槽覆写（尤其是每日自动存档）若遇极端断电或强制杀进程导致内容异常，玩家缺少上一份兜底。
  - **方案**：在 `save_to` 原子替换前，先将旧存档滚动备份为 `SaveDataXX.sav.prev`；若 `load_save` 解析失败，前端自动弹出提示并提供「从上一次完好备份恢复」按钮，不增加任何存档页复杂度。
- **[P0] 移动端低内存信号与音频焦点完整闭环**
  - **方案**：监听 Godot/平台内存告警通知主动调用 `_trim_memory_caches_for_background()`；同时加固“锁屏 / 来电 / 分屏 / 屏幕旋转瞬间”的触控状态复位（`_reset_touch_gesture()`）与音频暂停恢复状态机，避免出现“锁屏回来画面卡在按住状态”或“BGM 静音不恢复”。
- **[P1] 资源损坏优雅降级 + 黑匣子滚动日志**
  - **方案**：
    1. 若某张贴图解码报错（如异常 delta 或外部损坏），在 `Assets::load` 兜底返回 1×1 透明占位图并向前端发出一次性告警，避免整个事件链卡死；
    2. 在 `user://logs/` 保留最近 2 份滚动日志（上限 1 MB），崩溃或错误时自动记录 `map_id / common_event_id / opcode / last_assets`，大幅降低玩家报障排查成本。

### 8. 游戏操作优化（Controls & UX Ergonomics）

- **[P0] 移动端安全区适配（刘海屏 / 挖孔屏 / Home Bar）+ 触控落点微反馈**
  - **现状痛点**：现代手机多为 20:9 挖孔屏，`GameView.gd:L86` 的边缘滑动区（`TOUCH_EDGE_X := 60.0`）与底部操作区容易和系统返回手势、刘海区冲突；且点击屏幕无反馈时，玩家分不清是“没点中”还是“脚本在等待”。
  - **方案**：读取 `DisplayServer.get_display_safe_area()` 自动避让刘海与底部手势条；点击时在落点绘制一个极淡、150ms 消散的黑白水墨/圆环涟漪反馈，触控确定感大幅提升。
- **[P0] 移动端「长按快进（Hold-to-Skip）」+ 可折叠极简悬浮胶囊**
  - **方案**：
    1. 对话阶段长按屏幕 `0.4s` 自动进入快进，松手即停——比反复狂点轻松数倍；
    2. 屏幕角落提供一个极简、可半透明收起的悬浮小按钮（默认不挡 CG），展开仅放高频操作：「自动 / 快进 / 隐藏UI / 对话历史」，既不改动存档页，又彻底解决新手记不住双指取消和边缘手势的问题。
- **[P1] PC 端完整体验补全：手柄（Gamepad / Steam Deck）+ 滚轮回看 + 记住窗口状态**
  - **方案**：
    - 增加标准手柄映射（D-Pad/摇杆选菜单、A/B 确认取消、LB/RB 自动与快进、Y 隐藏 UI），直接兼容 Steam Deck 与 PC 手柄玩家；
    - 鼠标中键或 `H` 键一键隐藏对话框纯享立绘/CG；
    - 用轻量 `user://frontend.cfg` 记住上次的窗口缩放倍率、全屏状态、FPS 档位与滤镜偏好，重开即恢复。

### 9. 游戏功能升级 / 优化（Gameplay & QoL）

- **[P0 · 已完成 2026-12-09] 零成本上线「对话历史回顾（Backlog）」浮层**
  - **代码依据**：`crates/wolf-gdext/src/lib.rs` 已实现 `transcript() -> Array<GString>`（上限 200 条）；注意 `savegame::load_into()` 会清空运行时 transcript，因此跨读档回看需要像本轮 `GameView._backlog_mirror` 那样在前端保留会话镜像。
  - **方案**：PC 端向上滚动滚轮（或按 `L` 键）、移动端从胶囊/下滑呼出半透明水墨风对话历史浮层，支持上下滑动回顾最近 100 句台词，几乎零后端成本即可解锁视觉小说最核心的 QoL 刚需。
- **[P0 · 已完成 2026-12-09] 黑白漫画风专属：「夜间纸张护眼滤镜」+ 锐利像素/双线性缩放切换**
  - **方案**：
    1. 《単色》白底黑线在夜间手机/显示器上极其刺眼——加一个极简 2D 全屏后处理 Shader，提供「原色 / 柔和暖纸（Sepia 护眼）/ 暗夜低眩光」三档一键切换；
    2. 提供「整数像素锐利 / Sharp Bilinear」缩放滤镜开关，解决 `1024×576` 在 2K/4K 屏或高分手机屏上拉伸发糊的问题。
- **[P1 · 自动存档槽已完成 2026-12-09；仅跳过已读待做] 独立的自动存档槽位保护 + 「仅跳过已读（Skip Read）」**
  - **现状痛点**：`GameView.gd:L779` 默认把每日自动存档写进槽位 1，容易意外覆盖玩家手存的重要节点。
  - **方案**：支持在前端轻量设置中切换自动存档目标槽（默认可放在末尾槽位如槽 20，或允许关闭），避免误覆盖；同时记录 `(CommonEventID, CommandIndex)` 已读位图到 `user://read_history.bin`，实现二周目/全 CG 回收时的“仅快进已读、遇新剧情自动停”。

### 10. 其他高杠杆方向（Other）

- **[P1] 原生 Linux `x86_64` / Steam Deck 一键构建**
  - **方案**：底层已是纯 Rust + Godot 4.7，补一份 `tools/package-linux.sh`（导出 `x86_64` AppImage 或 tarball）即可原生零转译运行在 Steam Deck 与 Linux 桌面，拓展玩家群体的边际成本极低。
- **[P1] 标准化社区 Mod / 外挂补丁挂载机制**
  - **代码依据**：`Game::with_overlays_and_save_dir_and_media` 底层已经具备 overlay 覆写能力。
  - **方案**：约定 `user://mods/<mod_name>/` 按字母序自动挂载（仅允许覆写非 packed-delta 的独立素材或脚本补丁，严格保留 `asset_sources` 安全护栏），方便玩家未来无损加载民间精修汉化、高分重绘立绘或自制主题包。
- **[P2] 自动化视觉与性能回归门禁（Visual & Perf Regression Gate）**
  - **方案**：串联仓库已有的 `--auto-new-game`、`--pause-on-msg=` 与 `_print_perf_window()`，在每次大版本发布前自动跑一条 2–3 分钟的无头通关片段，对比关键帧图像哈希/SSIM 与 `wolf_max_ms / perf_upload_us_max / RSS 峰值`，把“画质零回退、帧率不劣化”固化为自动化的工程护城河。

---

## 第三部分：推荐落地节奏（分阶段实施建议）

| 阶段 | 聚焦主题 | 推荐优先落地项 | 预期收益 |
| :--- | :--- | :--- | :--- |
| **Phase 1（快赢·1–2 天）** | CI 提速 + 零成本 QoL + 内存安全 | CI 迁 `ubuntu-latest` + 补齐 Python/Shell 测试 + `ios-unsigned.yml` 加 Rust 缓存；上线 Backlog 对话历史浮层；后台挂起释放 GPU `atlas_texture`；`media-raw` 多线程化 | CI 快 50–70%；玩家立享对话回看；移动端后台存活率大增 |
| **Phase 2（硬核性能与包体·3–5 天）** | 渲染/显存/包体三大攻坚 | 图集脏矩形增量上传；`L8` 纯灰度缓存（直砍 75% 图片内存）；无损字体子集化 + 桌面/Android 激进 2D 模板裁剪；Android 只读数据零解压直读 | 切图掉帧尖峰降 80%+；单包再瘦 20–40 MB；Android 安装后 0 冗余 |
| **Phase 3（体验封神·按需迭代）** | 护眼与操作天花板 | 夜间纸张护眼滤镜 + Sharp Bilinear 缩放；移动端安全区/长按快进/极简悬浮胶囊；PC 手柄支持；存档 `.prev` 自动回退 + 已读跳过 | 媲美商业主机级 AVG 移植版的手感与完成度 |

---

## 第四部分：2026-12-09/10 本轮落地状态

### 4.1 已落地

| 路线图项 | 落地位置 | 验证 |
| :--- | :--- | :--- |
| 对话历史 Backlog（§9 P0） | `godot/scripts/BacklogOverlay.gd`；`GameView._open_backlog()`；会话镜像 `_backlog_mirror` | `backlog_overlay.gd`、`frontend_integration.gd` |
| 移动快捷栏（§8 P0） | `godot/scripts/QuickDock.gd` | `frontend_ui.gd`、`frontend_touch_routing.gd` |
| 护眼滤镜 + 缩放（§9 P0） | `DisplayFilterLayer.gd`、`display_filter.gdshader`、`QuickSettingsPanel.gd` | `frontend_ui.gd`、smoke |
| 安全区 + 触控涟漪（§8 P0） | `GameView._update_safe_insets()`、`TouchFeedback.gd` | `frontend_ui.gd`、真机项待确认 |
| 长按快进 + 隐藏 UI（§8 P0） | `GameView._update_hold_skip()`、`_enter_hide_ui()` | `frontend_integration.gd`、`frontend_touch_routing.gd` |
| `.prev` 回退（§7 P0） | `savegame::{write_save, previous_save_path, has_valid_previous_save, recover_previous_save}`；GDExt `previous_save_available/recover_previous_save`；`GameView._open_load_recovery_modal()` | Rust savegame 10 passed；`frontend_integration.gd` |
| `media-raw` 多线程（§2 P1） | `crates/wolf-game/src/bin/media-raw.rs` `decode_many()` | `media_raw_cli` 6 passed；真实 5 图并行/串行哈希一致 |
| 自动存档槽位（§9 P1 前半） | `FrontendConfig` `auto_save_slot`；设置面板步进器 | `frontend_ui.gd` |
| M8 首轮验收修补（2026-12-10） | `QuickSettingsPanel`、`QuickDock`、`TouchFeedback`、`GameView` 会话镜像与互斥 | 4 套 Godot 前端测试、smoke、Rust 389、Python 22、verify 64/1 SKIP |

### 4.2 文档订正

1. **transcript 不跨读档**：`savegame::load_into()` 调用 `clear_message_history()`，`loading_a_save_clears_the_transcript` 已固化该行为。Backlog 的跨读档回看由 `GameView._backlog_mirror` 维护，不是 Rust 后端能力。
2. **后台图集释放已完成**：`_trim_memory_caches_for_background()` 已释放 `atlas_texture`，原 §5 P0 项不再重复立项。
3. **Godot z_index 上限**：`CanvasItem.z_index` 为 `±4096`，前端层级实际映射为 `1000..1500`；原规格的 `999xx` 仅作逻辑编号。
4. **“仅跳过已读”仍未实现**：没有读历史后端，显示与辅助面板不画该行；路线图该项保留待做。
5. **首轮验收缺陷已收口**：激活分段描边/字重、关闭按钮对齐、桌面隐藏提示、快捷栏隐藏热区、设置关闭手势、重复台词镜像、隐藏 UI 释放保护均已修复并有回归断言；细节见 `docs/reviews/code_review_f6881207_m8_ui_ux_FIX_REPORT.md`。

### 4.3 未落地 / 后续

- `§2` CI 迁 `ubuntu-latest` + `cargo-nextest` + Python/Shell 并行 job；`ios-unsigned.yml` Rust 缓存。
- `§3` 字体子集化、Windows/Android 激进 2D 模板裁剪、`exclude_filter` 审计。
- `§4` 图集脏矩形增量上传、`frame()` SoA 传输、静止帧降频。
- `§5` `L8` 灰度 CPU/GPU 存储、音频缓存按字节预算。
- `§6` Android `BasicData/MapData` 只读直读、APK `media.pak` STORE 对齐、Windows 零碎文件打包。
- `§7` 资源解码失败占位降级、滚动黑匣子日志。
- `§8` PC 手柄完整映射（本轮仅 Backlog LB/View、Y 隐藏、A/B/方向键基础映射）。
- `§9` 已读记录 + “仅已读快进”。
- `§10` Linux/Steam Deck 打包、Mod 挂载、自动化视觉/性能门禁。
