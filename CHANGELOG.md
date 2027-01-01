# 更新日志（Changelog）

本项目遵循语义化版本控制（Semantic Versioning）。

---

## [Unreleased]（Workspace `0.2.0` 开发主干，**尚未公开发布**）

> 注：GitHub Releases 最新已发布正式版仍为 `v0.1.5`。本节记录 `master` 主干自 `v0.1.5` 以来（截至 `a65a12a`）完成的纯 Rust `wolf-shell` 六端演进、加固与打包闭环，不代表已创建 `v0.2.0` 标签或公开发布。

### HarmonyOS NEXT 全量移植与 `release-dist` 闭环（M17–M19）
- **阶段 1–3 完整接入（`82b4190` / `d42a377` / `3b04dde`）**：在 `wolf-render` 解耦 `winit`、在 `wolf-audio` 抽离 `cpal`，为 `aarch64-unknown-linux-ohos` 隔离全部桌面依赖（`rfd`/`gilrs`）；新增 `platforms/harmony/`（原 `harmony-shell/`）ArkTS Stage 薄宿主，接入 `XComponent` / GLES 帧循环、`OHAudio` 音频后端（含无锁原子中断状态机 `PAUSE`/`STOP`/`DUCK`/`UNDUCK`/`RESUME`）、`OH_NativeVSync`（60 Hz 限频 + 100 ms 看门狗/定时器回退）、`librawfile.z.so` 首次启动原子资源暂存（保留既有 `Save/System.sav`）、`DocumentViewPicker` 存档导入导出（无后缀过滤，由 Rust 严格校验内容）与 `auto_rotation_landscape` 双横屏锁。
- **不透明图标与 `release-dist` 规范产物（`45a864b` / `630ef6e`）**：统一生成 512×512 不透明 RGB 应用图标，`platforms/harmony/build_unsigned_hap.py` 支持 `--profile release-dist`（映射 hvigor `buildMode=release`），产出 `ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap` 及 `SHA256SUMS.txt`。

### 多端 P1 / P2 安全与稳定性加固（WO-021 / WO-M18 / WO-M19）
- **跨平台 P1 / P2 加固（`266abeb` / `d4f8fe1`）**：修复 OHOS 边界、资源暂存与多端异常路径；统一 Android / iOS / HarmonyOS 启动早期 `install_panic_hook()` 与 `flight_recorder.log`；`WolfIosHostBridge.m` 支持安全清理过期 `ImoutoLife-export-*` 临时目录，`WolfIosFilePicker.mm` 保留已有 `.sav`/`.zip` 扩展名；`ios_display.rs` 使用 `AtomicU32` 缓存主线程刷新率。
- **桌面端一致性修复（`630ef6e` / `959be04`）**：`platform_dialog.rs` 精细化 portal 探测并增加零 `unsafe` 父窗口绑定；`app.rs` 使用可用显示器边界恢复窗口位置、Wayland `outer_position` 失败保留旧坐标、支持解析 `GAMESCOPE_REFRESH_RATE` 并在创建后禁用非必要 IME；`ImoutoLife.desktop` 补充 `StartupWMClass=wolf-shell`；补齐 macOS 窗口标题与快捷键（`Cmd+Ctrl+F`、`Cmd+H/M/W/Q`、`Cmd+,`）对齐。

### Linux / macOS 打包闭环与 CI 7/7 门禁
- **Actions-only 跨平台编译与本地离线封装（`caac6d4` / `b288b87` / `b0007b4` / `caf1ae2`）**：新增 `.github/workflows/linux-shell-build.yml` 与 `macos-shell-build.yml`（仅编译二进制，不上传游戏 Data）；配合 `tools/package/linux_actions.py`（Docker 极简容器封装 `AppImage` + `tar.gz`）与 `tools/package/macos_actions.py`（本地离线组装 `ImoutoLife.app` 并打包 unsigned `.app.zip`），修复 `appimagetool` 依赖 `file`、Cargo build-dir 硬链接布局与 POSIX `0755` 权限。
- **CI 7-job 全绿门禁（`.github/workflows/ci.yml`）**：扩展为 `check-and-test`（Windows `--locked`）、`linux-check`（GTK-free `xdg-portal` + 合成打包）、`macos-check`（arm64 + 合成打包）、`android-check`、`ios-check`、`ohos-check` 与 `tooling-and-audit`（含 OHOS `auto_rotation_landscape` 与禁竖屏红线校验）。

### 仓库目录收拢与统一产物树标准化（M21）
- **平台宿主统一收归 `platforms/`**：将原根目录 5 个平台目录（Android / HarmonyOS / iOS / Linux / macOS 原生宿主与封装）统一迁移至 `platforms/{android,harmony,ios,linux,macos}/`，并补充总览索引 [platforms/README.md](platforms/README.md)。
- **发布产物树统一规范至 `dist/`**：将全部六端、CLI 与清单产物统一输出至顶层 gitignored 目录 `dist/<version>/{windows,macos,linux,android,ios,ohos,cli,manifests}/`，与 `work/out/` 临时开发缓存彻底分离。

### Windows 一机六端打包与 TUI 模块化（`a65a12a`）
- **`tools/package/tui/` 拆分重构**：将原单体 `tools/package_tui.py` 拆分为 9 个职责模块（`model` / `env` / `matrix` / `planner` / `runner` / `verify` / `ui` / `menu` / `cli`）与薄门面 `tools/package_tui.py`。
- **六端统一工作流**：新增 `linux-ci`、`macos-ci`、`release-six`（Windows 一机六端，支持 `--platforms` 与 `--reuse-latest`）及 `--matrix` 六端就绪度与跨提交 SHA 差异告警矩阵。

---

## [0.1.5] - 2026-12-24

### 发布（Release）
- **GitHub Release 已发布**：<https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases/tag/v0.1.5>
  （Release id `496328595`，标题 `v0.1.5 — 性能与稳定性版本 (Windows / Android / iOS)`，`draft=false`、
  `prerelease=false`，GitHub `latest` 已指向 `v0.1.5`）；注解标签 `v0.1.5`
  （tag 对象 `313921366f612eed16914820628f2fbfda3d8bac`）指向提交
  `9913657af9bad9d93a12aa2e17ecd46ad4271dda`（该提交相对出包源码 `e59f152` 仅修改 `CHANGELOG.md` 与
  `docs/milestones/M10_PERF_0.1.5.md` 两份文档，代码、资源与 Cargo 配置与出包源码完全一致）。
- **正式发布包（基于 `e59f152` 重打，含下文移动端图集热修）**：Windows 与 Android 于 2026-12-24 23:43–23:47
  在本地以 `release-dist` 发布配置（`standard-lossless`，T=0）从 `e59f152` 干净源码工作区重编
  `wolf-gdext` 并导出（打包时 `crates/wolf-gdext`、`crates/wolf-game`、`godot/` 相对 `e59f152` 无差异）；
  iOS 由 GitHub Actions `ios-unsigned.yml` run #23（run id `51617419600`，`head_sha = e59f152`，
  `head_branch = master`，`conclusion = success`）构建 engine-only IPA 后，经本地 `inject-ios-data.sh`
  以 `release_data.py` 干净 staging 注入零售 Data 生成完整 IPA。各包内嵌扩展日志版本均为
  `build v0.1.5`；包内初始存档均只有零售 `System.sav`（sha256 `aaf62fc5…`，无玩家槽位）。
  发布资产为以下 4 项安装包加 `SHA256SUMS.txt`（与 0.1.4 资产构成一致，LF 换行 415 B）：
  - `ImoutoLife-0.1.5-windows-amd64-setup.exe`（88,222,604 B，sha256
    `8e7354a9ca10404bcbd34a3e5677f0a683e6274c84592a0564d011c42d475315`）
  - `ImoutoLife-0.1.5-windows-amd64.zip`（94,207,051 B，sha256
    `32c993e29dba3d62bca9fc02efe92421de5d8e36175686c88636fda1dc01c366`）
  - `ImoutoLife-0.1.5-android-arm64.apk`（91,729,792 B，sha256
    `e03008bf0cda155964c6a7bcfaf1d0f0e42da9f70d26224eccb492a54872786e`；release 证书
    `568b54bb…` 与 0.1.4 相同，`versionCode=105` / `versionName=0.1.5`）
  - `ImoutoLife-0.1.5-ios-arm64-unsigned.ipa`（112,220,225 B，sha256
    `e0e3f8d533219de0265d6e9bf9634f473b1ee0b292693d4b8d998dcaa1ad8534`；已注入完整 Data 的
    无签名完整 IPA，`0.1.5` / build `105`）
- **包级核验**：`tools/release_audit.py` 对 Windows 目录、Windows ZIP、Android 目录与 iOS 目录四路均返回
  `RELEASE_AUDIT_OK`；Windows `Imouto Life.exe` 版本资源 `0.1.5.0`，`bin/wolf_gdext.dll`（2,691,072 B）
  含 `build v0.1.5`，在隔离副本上以隔离 `APPDATA`/`LOCALAPPDATA` 无头运行 `--entry=menu --frames=180`
  退出码 0（日志含 `[build v0.1.5]`，无 `SCRIPT ERROR`）；Android 内嵌 `libwolf_gdext.so` 为本次新编
  （2,473,880 B，与构建日志 strip 后字节数一致，含 `build v0.1.5`），`aapt` 与 `apksigner` 版本/证书核验
  通过（0.1.3/0.1.4 可直接覆盖安装）；iOS ZIP CRC 全过，`Info.plist` 为 `0.1.5` / `105`、
  `com.inusuku.imoutolife`、iPhone/iPad 双横屏，IPA 哈希与 `work/out/dist/ios/0.1.5/SHA256SUMS.txt` 一致。
  三端包内 `GameView.gdc` 解压后字节完全一致（605,644 B，sha256
  `661cecf98a86b50afc49d8322803672a43fd5c110a5ed28a1f2265d8a9c3dcc7`），与热修前旧包
  （605,772 B，`1511e1d4…`）不同，确认三端均包含 `e59f152` 新图集脚本。上传暂存目录
  `work/out/release-upload-v0.1.5/` 仅含上述 4 个包与 `SHA256SUMS.txt`（`sha256sum -c` 全过）。
  上述 5 个资产已全部上传至 GitHub Release：GitHub 服务端返回的 `size` 与 `sha256` `digest` 与本地包
  逐项一致（连续多次快照核验稳定），`SHA256SUMS.txt` 回读逐字节相同；engine-only IPA 与 `.idsig`
  均未上传，Release 上无多余资产。Release Note 正文包含 `PLAYER_GUIDE.md` 链接与手柄试验性说明，
  不含基准验证/计分内容。较 0.1.4 同口径资产体积缩小约 3.26%–4.41%。

### 版本与构建说明
- **版本号提升到 0.1.5**：`Cargo.toml` 的 `[workspace.package].version`（含 `Cargo.lock`）、
  `godot/export_presets.cfg`（Windows `file_version`/`product_version=0.1.5.0`、Android
  `versionCode=105` / `versionName=0.1.5`、iOS `short_version=0.1.5` / `version=105` 及各
  `export_path`）与 `GameView.APP_VERSION_FALLBACK` 同步提升；`README.md` / `README_EN.md`
  徽章、状态与下载说明同步到 `v0.1.5`（`0.1.3`/`0.1.4`/`0.1.5` 共用 release 证书可直接覆盖升级）。
  Android `versionCode=105` 高于 `0.1.4` 的 `9`，iOS `CFBundleVersion=105` 高于 `0.1.4` 的 `8`。

### 发版前热修（基于 `a2f39dd` 复核工单，2026-12-24）

- **存读档与重置**：`reset_to_title()` 不再清空存档模板，改为从已缓存 `system_save`、可写/只读数据目录的 `Save/System.sav` 或原 `base_save` 依次重建，「回标题 → 新游戏」后手动存档与 CE258 自动存档均可正常写入；`save_to()` 在当前有 BGM 而 `part2.bgm` 为空时重建 BGM 记录（NUL 终止 `path1`、`vars75_77=[音量,0,1]`），修复静音存档后后续存档永久丢音轨；`savegame::load_into()` 成功提交时重置 `ce258_running` / `auto_saved_frames`，避免跨档误触发自动存档覆盖；`reset_to_title()` 补清 `pointer` / `key_hold` / `repeat_bits` / `wheel` 与残留音效队列，回标题当帧立即 flush 三条 Stop，`boot()` 失败记入 `warnings` / `diagnostics`；`Game::load_save()` 成功分支同步重置突袭 HUD 跟踪（不误触 `CE279 v90` 下降沿清理）；`switch_map()` 移到目标地图读取解析成功后再 `stop_all()`，目标地图缺失/损坏不再软锁旧地图协程。
- **资产来源缓存与 Hide 范围**：`Assets` 元数据 FIFO 淘汰跳过仍驻留图像缓存的键，命中缓存时按缓存节点补录缺失的来源与差分深度，修复底图来源被挤出后 `media.pak` delta 被永久拒绝；非 span 形式 `150 Hide` 回退范围改为 `cmd.number`，不再用 `args[0]`（如 fade=0）误隐藏 `0..=number` 槽位。
- **Android 字体指标、触控与冻屏浮层**：Android `install_font_metrics()` 仅同步读取随包 `Lolita.ttf`（772 KiB），移除对 `/system/fonts` 系统 CJK TTC（18–35 MB）的启动期读取，缺失或解析失败记录警告并回退 em/half-em；`QuickDock` 增加 15,000 ms 孤儿触点超时（`tick` / `handle_event` / `GameView._prune_orphan_touches` 触发，匹配按下/拖拽刷新时间戳、抬手与 `reset_input` 清零），修复系统手势吞掉抬手后的触控软锁；冻屏抓帧浮层恢复只针对抓帧前实际可见的浮层并校验当前逻辑可见态（`DisplayFilter` filter mode、QuickDock `mobile` / runtime 可用态），`_release_freeze_viewport()` 与 `_clear_frozen_frame()` 主动断开 `frame_post_draw` 并恢复浮层，保持 `UPDATE_ONCE` 纯 GPU 路径。
- **离线测试基线**：`m14_visual_regression.rs` 在数据根缺少 `BasicData/Game.dat`、`TileSetData.dat`、`CommonEvent.dat` 时打印提示并跳过，修复 `work/out/no-data-for-tests` 空目录已存在时离线 `cargo test -q --workspace` 变红。
- **移动端图集溢出、独占页复用与尺寸元数据缓存**：`GameView.gd` 将桌面与移动端统一为 `ATLAS_MAX_PAGES := 24`（取消移动端沿用 16 页上限的限制，修复夜间多图层过场触发 `AtlasMissReason::Full` 导致高 Z 衣服图层延迟与连帧清表重传）；`_sync_atlas()` 允许同尺寸 `1024×576` 独占页复用 `ImageTexture.update()` 并按尺寸池化临时 `Image`（上限 4 档），消除 GLES3 换图反复销毁重建纹理；`Assets` 新增有界 `texture_sizes` 元数据缓存（2,048 条）使 `texture_size()` 淘汰后免重解码，`PagedAtlas::add_asset_region()` 在整图区域（`src == [0, 0, w, h]`）成功入图集后调用 `evict_non_base()` 消除非底图双份驻留同时保留 `WOLFDLT1` 底图与多格精灵表；`wolf-gdext` 在 `frame()` 与 `prewarm_draw()` 消费 `atlas.take_warnings()` 写入 `diagnostics` 并按 `1 / 每 60 次` 节流输出 `godot_warn!`，补齐图集溢出可观测性。
- **验证与边界**：`cargo fmt --check`、桌面与 Android 目标 `cargo clippy -D warnings`、隔离根离线 `cargo test -q --workspace`、真实数据 `wolf-cli verify`（PASS 64 / 1 SKIP）与 `m14` 基线、`release_audit --repo-scan`（`leaks=0`）、Python `tools`（49/49）与 `tools/package`（71/71）、Godot 无头冒烟（`smoke` `pictures=4 sprites=4`、含新增触控/冻屏回归及存档脚本）全部通过。新增 12 个 Rust 回归单测与 QuickDock/冻屏 GDScript 回归用例；Android 侧另通过 `aarch64-linux-android` 交叉 `clippy -D warnings` 与 `cargo check` 验证。

### 性能、内存与包体优化（2026-12-20 ~ 2026-12-24）

- **三端定制模板瘦身（`PERF-06`）**：`tools/build-godot-template.sh` 的 aggressive 模板
  切换 `text_server_fb` 并裁剪 13 项 2D 零依赖模块；三端 `4.7.2-aggressive` 模板重编后，
  Windows 模板 `52,120,576` → `40,628,224 B`（**-22.1%**）、Android 模板
  `21,775,866` → `17,673,150 B`（**-18.8%**）、iOS 模板 zip `245,850,610` →
  `226,600,724 B`（**-7.8%**）。
- **全链路性能改造 Phase 1–3（`f9fea8f`）**：`wolf-gdext` 扁平精灵 FFI 通道（12 floats /
  4 ints）+ Rust 侧稳定 `z` 排序；`GameView.gd` 零分配双指针归并绘制（移除 `sort_custom()`
  与每帧字典包装）、`_BlendBatch` 签名脏重绘、按键掩码零分配短路；`DisplayFilterLayer`
  改硬件 `BLEND_MODE_MUL` 消除全屏 `hint_screen_texture` 回拷；`Assets` 单次
  `into_decoder()`、单遍掩码拷贝、O(1) 双向链表 LRU（差分命中 touch 底座）与 `media.pak`
  快照跳过重复 `canonicalize`；`WorkerThreadPool` 异步 BGM/BGS 解码（带代际校验）与
  常用 UI SE 延迟预热；`WolfText` 段落缓存按字体实例 ID 分键并在重载/退出时清空。
- **图集内存回收与桌面 S3a/S3b 收口**：`PagedAtlas` 空闲页回收
  （`IDLE_RECLAIM_MIN_ACTIVE_PAGES=12`、`IDLE_RECLAIM_AFTER_FRAMES` 300→900），
  桌面 24 页上限；`Assets` 增加差分底座引用计数与 `load_for_atlas()` /
  `evict_non_base()`，按 `scene_epoch` 在切图、回标题与读档后回收非固定页；
  桌面资产缓存 `DESKTOP_ASSET_CACHE_BYTES` 保持 **64 MiB**（`WOLF_ASSET_CACHE_MB`
  可覆盖；曾试降 24 MiB 导致 S3b 退化到 3.47 FPS，已回退并留约束注释）；
  音频缓存上限 64 条 / 24 MiB；`SaveSummaryCache` 代际与指纹缓存 + opcode 221 的
  `Rc<SaveFile>` 缓存（16 条）。
- **静止降帧开关**：`IDLE_THROTTLE_ENTER_FRAMES=180`；桌面默认关、移动端默认开；
  `--idle-throttle` / `--no-idle-throttle` 与 `WOLF_IDLE_THROTTLE` 覆盖
  （CLI 优先）；配置只写 `user://frontend.cfg` 的 `[frontend]` 段，不进存档；
  `QuickSettingsPanel` 扩为 5 行并新增第 5 行「静止降帧」。
- **图集同步与 1% Low 离线优化**：`_sync_atlas()` 以 total revision 做 `O(1)`
  稳态早退；普通页固定 `1024×512` / `1024×1024` 两档纹理，同档内容只
  `ImageTexture.update`，跨 512 行只 resize 一次，全部页共享一个临时 `Image`；
  `--log-perf` 新增超 16 ms 的 `perf-spike` 明细（wolf / copy / upload /
  rebuild / resize / draw）。
- **Android 中文字体与 Lolita 子集**：Android 优先加载数据目录 `Lolita.ttf`，
  粗体复用同一 `FontFile` 加 `embolden=0.22` 并保留系统 fallback；iOS/Windows 的
  CJK 校验同步加强。字体子集由 **11,949,844 B / 35,893 glyphs** 降到
  **772,332 B / 2,254 glyphs**（2,248 字符，约 -93.5%），原字体备份在
  `work/out/font_subset_backup/Lolita.full.ttf`。
- **基准计分 v2**：ImoutoBench 保持采集 `spec_version = 1.1`，新增独立
  `scoring_version = 2.0`（两种口径分开报告）；冻结 26 轮 PC 原始数据按 v2 复算综合分
  **112.65**（load 115.25 / smoothness 125.17 / efficiency 95.67），v1.1 历史口径 **97.23**
  保留；另一轮 PC v2 实测综合分 **98.10**（S1–S3b 约 60 FPS）。
- **12-23 发包前 14 项整改（`b0ee5bb`）**：QuickDock / Toast / 徽章移出顶部 HUD 并补齐外边
  收起、抬手吞噬与多指吞并；Backlog 只由主滚动触点驱动并在 100 ms 停顿后清惯性；
  图集失败不再提交 generation；异步 BGM/BGS 后台取消后恢复实际播放曲目；
  前台低内存立即恢复渲染、后台仍只 trim；Android 仅在 `Lolita.ttf` 缺字时懒挂
  regular/bold 系统 fallback；GPU `UPDATE_ONCE` 冻屏抓帧临时隐藏三层浮屏；
  Rust 读档停旧 BGS、命令单路径消费；回标题补齐缓存 / 侧栏 / CE258 / 自动存档 /
  SE 清理；iOS 大存档导出复制移到后台队列并迁移 iOS 14+ 导出 API；打包审计强制
  iOS Data 验证、delta 媒体 staging 校验后原子替换、下载重定向强制 HTTPS。
- **离线门禁**：`cargo fmt` / 桌面与 Android 目标 `cargo clippy -D warnings`、隔离数据根的
  `cargo test -q --workspace`、Godot **27 套**无头脚本、`tools` 49/49、`tools/package` 71/71、
  `release_audit --repo-scan`（`leaks=0`）全绿；`wolf-cli verify` PASS 64 / 1 SKIP。
  实机指标边界：Android 子集 APK 真机冷启动/内存与懒字体回退、PC S3a/S3b 1% Low 的实机探针
  与 iOS 真机启动未在离线轮实测；原 235 MB / 300 MB / 100+ 计分目标未全部达成（见
  `docs/milestones/M10_PERF_0.1.5.md` §6、§8）。

### 12-20 三片安全加固与供应链收口（Batch A/B/C）
- **三片加固（8 P1 + 25 P2，`e0b2891` / `48b9f2c` / `27123ce`）**：`wolf-format` /
  `wolf-save` / `wolf-vm` / `wolf-audio` 解析边界、解压展开上限、`media.pak` 原子写与音频
  声道/解码上限；`wolf-game` / `wolf-render` / `wolf-gdext` / `wolf-cli` /
  `wolf-launcher` 原子替换根目录沙箱、图像/图标缓存与文件句柄上限、路径包含性收紧；
  GitHub Actions 第三方 action 固定 commit SHA、从 `project.godot` 移除开发期调试插件配置
  并不随包导出开发插件、`release_audit` 增强仓库与发布包扫描、RayBurst 下载与模态处理加固。
- **注入与字体缓存修复**：iOS 注入前强制 `release_data.py stage-ios` 生成干净 staging
  Data（manifest 白名单、零售 `System.sav`、必需含 `media.pak`，本地游玩过的 `Data/`
  不会把玩家存档带进 IPA）；`WolfText` 缓存按 `font.get_instance_id()` 分键并在存档迁移
  重载与退出时清空；`pack_review_bundle.py` 在 Python `tarfile` `data_filter` 解包前逐成员校验。

### 三端发布工具链与 iOS Actions 改造
- **三端默认使用 aggressive 定制模板**：`package-godot.sh`、`package-android.sh`、
  `package-ios.sh` 统一通过 `tools/package/custom_template_lookup.sh` 自动发现
  `work/out/godot-template/out/*-aggressive/{windows,android,ios}/` 下最新且非空的
  模板；显式 `--template` / `GODOT_TEMPLATE_*` 仍最高优先，官方 `export_templates`
  仅在找不到定制模板时回退。Android debug/release 分别写入
  `custom_template/debug` / `custom_template/release`；模板编译一次后可重复复用，
  每次打包不重编模板。`package-android.sh` 与 TUI 同时补齐 Android SDK 自动探测
  （校验 `platform-tools` / `build-tools`，自动导出 `ANDROID_HOME` /
  `ANDROID_SDK_ROOT`），仪表盘与预检显示“定制/官方回退/缺失”。
- **TUI iOS 链路（`tools/package_tui.py`）**：`ios` profile 改为“GitHub Actions
  构建 aggressive iOS 定制模板 + engine-only IPA → 本地 `inject-ios-data.sh`
  注入 Data 生成 full IPA”，不再要求本机 macOS/Xcode；`all` 宏纳入 iOS
  （`cli → playable → godot → android → ios`，自动复用 `godot` 产出的
  `Data/`）；新增 `--ios-ref` / `--ios-run-id`；`ios-inject` 保留为手动兜底，
  补齐 `--skip-build`、字体自动探测与含 `media.pak` 的 Data 回退；注入成功后
  更新 `work/out/dist/ios/<version>/SHA256SUMS.txt`；环境仪表盘新增官方导出模板
  （Windows/Android/iOS）、Android Rust target、GitHub Actions 就绪度与 iOS 字体
  状态，显示 Android debug/release keystore 存在性（不读取口令），并拆分
  Windows/NSIS 与 Android/JDK/NDK 行；新增 RayBurst 下载器状态行、交互菜单
  `[r]` 本地配置/检测入口与 `--no-rayburst` 开关。
- **iOS Actions helper（`tools/package/ios_actions.py`）**：仅用 Python 标准库
  触发并轮询 `ios-unsigned.yml`（传入 `version`/`request_id`），按
  `GH_TOKEN` → `GITHUB_TOKEN` → `work/out/github_token.txt` → `gh auth token`
  → `git credential fill` 自动尝试凭据；校验 artifact digest、
  `SHA256SUMS.txt`、ZIP CRC、模板必需文件并拒绝含 Data 的 IPA；跨域重定向剥离
  `Authorization`，安全解压并清理临时目录；下载 engine-only IPA 到
  `work/out/ios-actions/ImoutoLife-<version>-ios-arm64-unsigned-engine.ipa`，
  定制模板到 `work/out/godot-template/out/4.7.2-aggressive/ios/ios.zip`；
  记录 `ios.template.json`，本地模板校验通过且哈希与本次 run 一致时跳过模板 artifact
  重复下载（Windows/Android 继续复用本地 aggressive 模板，iOS Actions 继续命中
  模板 cache）。
- **RayBurst 优先下载（`tools/package/ios_actions.py`）**：Actions artifact 下载
  在配置可用且本机 RayBurst 可达时优先走本地下载（先 Aria2 JSON-RPC 29100，
  再 Extension API 29110），配置缺失、不可达、桌面端取消、超时或失败自动回退
  内置 HTTP。配置优先级：RayBurst 桌面端 `config.json` 自动探测 →
  未跟踪的 `work/out/rayburst.json`（TUI 菜单 `[r]` 写入，Windows 仅当前用户
  ACL）→ `RAYBURST_*`/`LWSMF_RAYBURST_*` 环境变量 → helper 端口/目录参数；
  仅允许回环地址，密钥不打印；`--no-rayburst` / `LWSMF_NO_RAYBURST=1` 可禁用。
- **导出预设版本同步（`tools/package/export_preset_template.py` 与三端打包脚本）**：
  `--version` 打包时在导出前临时写入 `godot/export_presets.cfg` 的版本字段并
  在退出（含失败）时由 trap 恢复：Windows `file_version`/`product_version`
  补足四段，Android `version/name`/`version/code`，iOS
  `application/short_version`/`application/version`；Android versionCode 与
  iOS build 统一按 `major*10000 + minor*100 + patch` 计算（`0.1.5` → `105`）。
  修复直接以 `--version 0.1.5` 打包 Godot Windows 时因静态预设版本与目标版本不一致
  而中止的问题，无需先手工提交预设版本号。
- **玩家操作指南与手柄定位**：新增根目录 `PLAYER_GUIDE.md`（三端安装、键鼠/触控快捷键与手势、手柄键位、存档导入导出、Mod/TSV 边界与黑匣子诊断指南），`README.md` / `README_EN.md` 下载说明与文档索引同步链接；手柄适配对外统一标注为**试验性功能**。
- **CI 工作流（`.github/workflows/ios-unsigned.yml`）**：`workflow_dispatch`
  新增 `version` / `request_id` 输入与 `run-name` 标识，安装 Python 3.11 并校验
  版本，打包命令显式透传 `--version`。
- **验证**：Python `tools` 37/37、`tools/package` 59/59（当轮计数）；`py_compile`、全部
  `tools/**/*.sh` 的 `bash -n`、`ios-unsigned.yml` YAML 解析与
  `release_audit.py --repo-scan`（`leaks=0`）通过；`package_tui.py --profile ios
  --dry-run --force` 与 `--profile all --dry-run --force` 均 exit 0 且不联网；
  在 `APPDATA` / `LOCALAPPDATA` / `GODOT_EXPORT_TEMPLATES` 均指向空目录且未传
  `--template` 的隔离环境下，`package-godot.sh --version 0.1.5 --skip-build
  --no-setup` 与 `package-android.sh --version 0.1.5 --debug --skip-build`
  均通过默认定制模板真实导出：Windows exe `FileVersion`/`ProductVersion` 为
  `0.1.5.0`，Android `aapt` 读取 `versionCode=105` / `versionName=0.1.5`，
  两端导出后 `export_presets.cfg` 均由 trap 恢复原静态预设（当轮记录为当时的
  `0.1.4.0` / `0.1.4` / `9` / `8`），Android 临时 `godot/android_data` 自动清理；
  本机 RayBurst 探测可达（`rpc:29100`）；GitHub Actions 只读认证解析成功（`source=git-credential`）。

### 安全纵深加固与长尾收口（P1-W1–P2-W4，12-18）
- **打包与发布（P1-W1/P1-W2）**：`package-godot.sh` 的排除过滤器改为逐 token 校验；
  `package-ios.sh`/`ios_inject_data.py`/`package-playable.sh` 强制 `release-data.manifest`
  白名单并拒绝 `SaveData*.sav`；`release_audit.py` 支持无 Git 目录安全遍历；所有打包入口统一
  版本正则与 `work/out` 删除边界；`package-playable.sh` 改用 Python 替换；`render_nsis.py`
  单次 `re.sub` 并拒绝注入字符；模板哈希改用相对文件名。
- **存档与移动端前端（P1-W3/P1-W4）**：`savegame.rs` 统一原子 `.tmp`/`.prev` 写入并接入
  `Game::save_to`/`write_system_settings`；导入 `System.sav` 后退出不再被旧内存覆盖；读档/回标题
  全量重置运行时与画面状态；Opcode 222 写系统变量后同步 Part2；iOS 文件选择器补超时取消、
  单调 request_id、后台 `NSFileCoordinator` 64 MiB 流式拷贝；Android 清单与 `blob_suffix`
  校验、`_replace_file_atomic` 备份-交换-恢复、低内存缓存裁剪。
- **Rust 解析/VM/存档/游戏层（P2-W1–P2-W3）**：`wolf-format` 全部解析器补 `checked_*` 运算、
  显式解压输出上限、目录 DAG visited/条目上限、路径穿越拒绝、零尺寸/层截断与编码校验；
  `wolf-vm` 公共事件改 `BTreeMap<u32, Arc<Program>>`、Opcode 121 批处理按帧预算恢复、
  字符串 1 MiB 上限、稀疏 `sys_strings` 与实例 id 回绕避碰；`wolf-save` 保留原始名称字节、
  补 Part1/Part3 哨兵与克隆提交；`wolf-game` 存档/补丁路径限定、`wrapping_div/rem`、行数上限、
  饱和算术、Mod 地图去重、CP932/GBK 写回与 `image::Limits`。
- **渲染/音频/CLI/gdext/Godot/打包工具（P2-W4）**：`wolf-render` 空文本清理与设备限额；
  `wolf-audio` 同曲 per-voice 音量、BGS 独立增益、`Engine::resolve` 越界拒绝、解码限额、
  32 路 SE 上限与无分配 `render_into`/`try_lock`；CLI/launcher 用 `args_os()`、原子写与
  `--blob-suffix`/F12/`titles_indexed` 修复；`wolf-gdext` 只读 diagnostics、资产缓存/图标
  上限、`SendMessageW` 前释放锁、临时文件根校验与 iOS Simulator/Device 分支；`GameView.gd`
  延迟 SE 游戏帧队列、日志脱敏、viewport 断开、6 键上下导航与 iOS 选择器暂停 tick；打包工具
  随机临时名/配置锁/符号链接拦截/Keystore env/Godot 超时 `killpg`。
- **验证**：`cargo fmt`/`cargo clippy --workspace --all-targets -D warnings`/零数据
  `cargo test --workspace` 全绿；`wolf-cli verify` PASS 64 / 1 SKIP；Python `tools` 25/25、
  `tools/package` 27/27（当轮计数）；`release_audit.py --repo-scan` `leaks=0`；`smoke-godot.sh`
  27 套全绿（`pictures=4 sprites=4`）。

### 修复与加固（`da945228` 全量审查复核整改 W1–W6 与第二轮 R2-W1–W6）
- **Rust 安全与边界防御（W1）**：`ios_file_picker` 增加 `cancel_pending()`、
  `ExtensionLibrary::on_stage_deinit(InitStage::Scene)` 清理挂起回调与
  `poll_result()` 有效性守卫，并在 `WolfCopyIntoAppTemp()` 限制拷贝文件
  `<= 64 MiB`；`wolf-cli play` 去除可达 `unreachable!()`；`assets.rs` 统一
  `decode_image_bounded()`（`ImageReader` + `Limits` + `into_dimensions()` 预检）；
  `exec.rs` `op121 0x800` 改用 `wrapping_abs()`，`bytes.rs` 数组 EOF 报错改用
  `saturating_mul(4)`。
- **引擎状态机与 FFI 性能（W2）**：`Game::can_idle_throttle()` 补齐呼吸缩放、
  序列帧动画、`EFFECT_BLINK` 与 `WaitState::Frames(_)` 判定；新增单调
  `transcript_revision`，消除 `GameView.gd` 每帧全量拷贝 `wolf.transcript()`；
  `savegame.rs` `.prev` 备份/检测/恢复强制校验 `checksum_ok()`；
  `clear_transient_prompts()` / `reset_to_title()` / `install_map()` 补齐
  `replies`、`screen_tint`、`screen_transition` 与鼠标态清理；补齐无数据点击优先级单测。
- **跨端输入与 UI/UX（W3）**：移除 `_update_safe_insets()` 对手柄虚拟光标的
  物理矩形重设并支持鼠标按下立即隐藏；`QuickSettingsPanel` 支持手柄方向键/A/B
  操作且第 2 行点击校验命中框，浮层关闭即时arm `_modal_release_guard`，模态框
  鼠标点击区与触控对齐；`QuickDock` 改为触控索引追踪；`_compute_safe_insets()`
  按 16:9 `aspect="keep"` 实际画布折算安全区并下移移动端 Toast 避让 `QuickDock`；
  修复 Android 手柄 `[0.45, 0.55]` 扳机半程卡死与 B 键 100ms 去重；长按快进
  >15s 不中断且遇选项自动停、孤儿触点清理仅移除超时索引。
- **后台恢复、安全加固与隐私合规（W4）**：`_bg_resume.sav` 在切回前台、手动/自动
  存盘时清理并增加 `mtime` 防回滚；`CrashFlightRecorder` 增强含空格/中文用户名、
  UNC、iOS Bundle/AppGroup、Android `/data/data/` 与环境变量脱敏，`_line_has_clean_exit()`
  严格匹配 `[clean_exit]`；存档 ZIP 校验 EOCD 注释长度、中央目录尾字节、异常
  `method!=0 && compressed==0` 与 `64 MiB` 总量上限，单 `.sav` 导入限 `32 MiB`，
  拒绝 `_` 前缀、非法字符与 Windows 保留设备名；脱敏历史报告个人邮箱与本机路径，
  `release_audit.py --repo-scan` 覆盖全部跟踪文本文件（排除 `godot/addons/`）并
  放行 `*.mps` 资源，`_verify_checksums()` 拒绝越权路径。
- **桌面窗口、CI、测试与导出（W5）**：`_save_window_position()` 跳过最小化/最大化
  并在全屏时改存前置窗口位置；以显式 `_has_windowed_position_before_fullscreen`
  与 `_compute_clamped_window_rect()`（中心点/最大交集屏幕判定）修复负坐标副屏与
  Windows DWM `x = -7` 边框误居中；`ios-unsigned.yml` 补 `fetch-depth: 0`，`ci.yml`
  新增 Python 工具单测、`release_audit --repo-scan` 与红线校验 job；`parity-godot.sh`
  兼容 Linux/macOS 并增加 `PARITY_MAX_MAE=2.0` 阈值；iOS 导出预设排除 Windows 图标；
  `tools/smoke-godot.sh` 接入 `android_staging_async.gd`、`android_touch.gd`、
  `startup_error_and_f11.gd` 与 `crash_flight_recorder.gd`（共 24 套无头脚本）。
- **W6 同步**：文档、交接台账、脚本元数据与忽略规则同步（`397a382`，文档与配置整理）。
- **第二轮复核整改（R2-W1–R2-W6，`7c6966f`–`d609302`）**：`wolf-save` 累计空 vardb 行数
  上限、存档导入失败回滚与文件名规范化；`_bg_resume` 读写竞态修复、后台 trim 清空 VRAM
  批次引用并抑制静止重绘；触控长按快进/鼠标与触控切换/浮层重置/Backlog 镜像与 Android
  staging 取消加固；iOS 文件导入 `request_id` 关联、呈现看门狗、跨层取消与临时目录清理；
  崩溃日志脱敏规则与发布审计正则、iOS CAS 缓存与打包脚本收紧；消除测试假绿 skip/断言、
  接入 `text_probe` 与零数据 Godot CI（`d609302`）。

---

## [0.1.4] - 2026-12-13

### 发布（Release）
- **GitHub Release `v0.1.4`（Latest）**：Release ID `480244829`，注解标签
  `v0.1.4` 指向 `9486630`（运行二进制基于 `0492ede` 全平台适配 T1–T7 + P3 微调），
  共上传 5 项经校验资产：
  - `ImoutoLife-0.1.4-windows-amd64-setup.exe`（91,193,509 B）
  - `ImoutoLife-0.1.4-windows-amd64.zip`（98,549,673 B）
  - `ImoutoLife-0.1.4-android-arm64.apk`（95,043,574 B）
  - `ImoutoLife-0.1.4-ios-arm64-unsigned.ipa`（116,761,513 B，完整 Data 注入版）
  - `SHA256SUMS.txt`（415 B）
  同步将 `v0.1.0`–`v0.1.3` 规范为注解标签并统一既有 Release 说明格式。

### 版本与构建说明
- **版本号提升到 0.1.4**：`Cargo.toml` 的 `[workspace.package].version`、
  `godot/export_presets.cfg`（Windows `file_version/product_version=
  0.1.4.0`、Android `versionCode=9` / `versionName=0.1.4`、iOS
  `short_version=0.1.4` / `CFBundleVersion=8`）与
  `GameView.APP_VERSION_FALLBACK` 同步提升；Godot smoke 继续校验
  `APP_VERSION_FALLBACK` 与 Cargo 版本一致。三端打包输出一律落到
  `work/out/dist/**/0.1.4/`。
- **Windows 0.1.4**：Godot 4.7.2 aggressive 定制模板 + `standard-lossless`
  基于 `0492ede` 重打，`work/out/dist/godot/0.1.4/`（22 文件 / 140,031,317 B）、
  便携 zip `98,549,673 B`、NSIS 安装包 `91,193,509 B`；`release_audit` 通过，
  打包后 headless 180 帧 exit 0 且日志含 `[build v0.1.4]`。
- **Android 0.1.4**：正式 release 证书签名的 arm64-v8a APK `95,043,574 B`，
  证书 SHA-256 `568b54bb…` 与 0.1.3 一致（可覆盖升级），`versionCode=9`、
  `versionName=0.1.4`，`verify-apk --require-so` 通过。
- **iOS 0.1.4**：由 `ios-unsigned.yml`（run `49086734592`，macos-latest，
  提交 `0492ede`）产出 engine-only IPA `26,647,365 B`，再在 Windows 用
  `inject-ios-data.sh` 注入 0.1.4 数据与 CJK 字体，得到 full IPA
  `116,761,513 B`，SHA-256 `2d25985a…`。`Info.plist` 为 0.1.4 / build 8，
  iPhone 与 iPad 均左右横屏，CRC 全通过，`release_audit --platform ios` 通过。
  engine-only artifact 仅作构建注入用途，未挂到 Release。
- **跨平台体验适配（T1–T7）与格式化收口**：完成触控选项行高 `36.0 px`（桌面保持
  `27.0 px`）、iOS 后台音频释放与断点续播、`_bg_resume.sav` 后台保活快照、
  `can_idle_throttle()` 静止低功耗、右摇杆虚拟光标、15s 孤儿触点自愈与 8 KiB
  `CrashFlightRecorder` 崩溃黑匣子（`ae2a063` / `0492ede` / `9486630`）。
- **空间清理**：清理旧包体与暂存产物后 `du -sh .` 为 **1.9 GB**（`9486630` 发布前
  实测）。

### 构建（Changed）
- **真无损媒体包 v2**：`WOLFDLT1` 新增 Mode 3 稀疏透明掩码与深度 ≤3
  有界差分树；新增 `media-raw`，以运行时同款 Rust 解码器输出 RGBA，消除
  Pillow/Rust JPEG IDCT 差异。JPG 纳入 VP8L 与 APP1/APP13/COM 剥离，
  三端统一走 `standard-lossless`。本作真实媒体 `113,002,637 B` 经 staging
  降至 `70,907,383 B`，`media.pak` 由旧 `82,949,312 B` 降至
  `69,887,520 B`（`-15.75%`）；671 张图像严格 `max_channel_diff == 0`，
  音频原字节直拷。详见
  `docs/reviews/lossless_delta_v2_media_compression_FIX_REPORT.md`。

### 修复（Fixed）
- **横屏传感器跟随（0.1.3 三端重打）**：`godot/project.godot` 显式设置
  `window/handheld/orientation=4`，`GameView._ready()` 在非 headless
  移动端再调用 `DisplayServer.screen_set_orientation(SCREEN_SENSOR_LANDSCAPE)`；
  Android/iOS 打包预检与 Godot smoke 增加精确配置闸门。Android
  `versionCode=8`、iOS build `7`，三端均使用 aggressive 定制模板与
  `standard-delta` 媒体包重打。iOS 工作流增加按模板输入哈希的
  Actions cache；缓存未命中时校验并复用上一轮成功 artifact，命中后写入
  缓存，不再重编定制模板。提交 `d122fb5`；验证与哈希见
  `docs/reviews/sensor_landscape_investigation_and_workorder_FIX_REPORT.md`。
- **屏幕方向配置调整**：提交 `8f162ec` 移除 `godot/project.godot` 中固定的
  `window/stretch/aspect="keep"` 与 `window/handheld/orientation=0`；
  `d122fb5` 随后按横屏工单显式启用传感器横屏，详见上一条。
- **`bee519fe` 静态审查收口**：清除 `savegame.rs` 测试注释中的
  `U+000C` 控制字符（原报告误记为尾随空格）；Android 包版本号升至
  `versionCode=7`，iOS build 升至 `6`，版本名仍为 `0.1.3`。修复报告见
  `docs/reviews/full_static_code_review_bee519fe_FIX_REPORT.md`。
- **`c87462a2` RNG 验收 CI 收口**：把 `bytes.rs` 测试模块移到生产辅助函数之后，
  删除根 workspace 未使用的 `authors`，并将 5 处确定性 RNG 测试改用
  `from_game_with_live(..., false)`，避免 `WOLF_LIVE_RNG=1` 环境偶发失败。
  同时修复测试中的恒真范围断言；`cargo clippy --workspace --all-targets
  -- -D warnings` 已通过。
- **零售 PRNG 对齐（RNG 审计）**：`WolfRng` 由 `Game.dat` 的 7-bit
  static-randoms 表改为 Park–Miller MINSTD + `2_000_000_000` 拒绝采样，
  `op121 bin=6` 使用闭区间取模且零宽也推进。补黄金序列、拒绝采样、大跨度
  端点覆盖、卡方均匀性与 S/L 分叉测试；更新 PRNG 调研、数据定稿与攻略正文
  中已作废的 cursor/表项推断。完整 `wolf-game` 的既有 `SaveData01` 夹具
  漂移已在 `017a1cb` 基线对照确认，与本轮无关。
- **`fb7cab87` 验收报告收口**：修复奇数 `0xA1` 扫描在 `。`/`…` 等 GBK
  标点后未消费尾字节、导致后续字符边界错位的问题，并补充标点前缀回归。
  四个打包入口默认增量重建 `wolf-cli`，`--skip-build` 复用
  `target/release` 时校验 `clean-data --help`；`inject-ios-data.sh`
  新增同语义开关。Android `--no-clean-text` 不再多余重算 manifest。
  `clean-data` 新增 5 条端到端测试，覆盖幂等、`.blob`、非显示目标拒绝、
  哈希不符中止与数据库幂等。
- **显示层乱码与残留文本双轨修复**：`decode_wolf_str` 新增高特异性 GBK 坏字节
  归一化，修复奇数 `0xA1` 与末尾截断 lead；全语料 `U+FFFD` 归零，修复集合严格
  限于 5 个已审计 payload，`op250` 标签 0 变化。新增 `wolf-cli clean-data`，
  在 Windows/Android/iOS staging 中按 SHA-256 规则写回 UTF-8，并强制重解析、
  比对非目标字符串与 `op250` 标签；Android 额外支持 `.blob` 并重算 manifest。
  `CE280`、`CE247/CE259/CE301/CE303` 与 `DataBase 25:1:9` 已纳入规则，
  三端打包脚本与 TUI 支持 `--no-clean-text` 对照开关。
- **外部存档导入 OOM（P0）**：`VariableType::parse` 不再允许
  `numeric == 0` 绕过剩余字节检查。空字段配置限制为 65,536 行，非空配置按
  每字段至少 4 字节校验，并限制行向量预分配；恶意 `.sav` 不再能借
  `u32::MAX` 行数触发巨量分配。
- **差分底图来源混用（P1）**：`WOLFDLT1` 现在区分 `media.pak` 与外部来源。
  `media.pak` 内的 delta 只接受同样来自 pack 的底图；overlay、散文件或
  byte patch 覆写底图时返回 `Delta` 错误，不再静默合成错图。裸文件 delta
  测试夹具保持兼容。
- **GDExtension 读档软锁（P1）**：`WolfGame.load_save()` 改用
  `resume_loaded_map_with_fallback()`，与游戏帧内读档一致；地图快照无法
  匹配时回退 `SampleMapA`，避免有画面但没有活动地图事件。
- **版本与隐私回归（P1）**：Godot 的 `APP_VERSION_FALLBACK` 升至 0.1.3，
  smoke 校验其与 Cargo 版本一致；`package_tui.py` 删除本机私人 Godot
  路径，并在 Cargo 版本无法解析时明确失败。`setpath.ps1` 改用
  `$PSScriptRoot`；Android JDK/NDK、Godot 与 Ghidra 工具链改由环境变量、
  `PATH` 和通用目录探测，删除脚本与说明中的本机私人盘符。
- **防御边界与音频对称性（P2）**：差分路径大小写比较统一为 ASCII 小写；
  `blit_rect` 增加跨行、偏移和加法溢出检查；重复的 BGS 同曲指令会即时
  更新当前音轨音量且不重启播放。
- **打包效率**：`delta_media.py` 分组阶段不再对全部图片重复 `load()`，
  保留相同的媒体格式与输出结果。
- **CLI 打包器**：Android 预检会从 `JAVA_HOME` / `JAVA21_HOME`、常见
  Windows JDK 安装根、`ANDROID_NDK_HOME` / `ANDROID_SDK_ROOT`、SDK
  `ndk/` 与已挂载盘符的 `ProgramData/android-sdk` 自动发现 JDK 与 NDK；
  `--profile verify` 不再把 `checksums.txt` 的 `#` 注释行误报为坏校验行；
  `ios-inject` 默认选择已含 `media.pak` 的打包 Data，并拒绝注入缺少
  `media.pak` / `Save/System.sav` 的目录。
- **打包工具链与 debug 隔离**：`package_tui.bat` 优先 `PYTHON_BIN` /
  `py -3`，TUI 将同一解释器传给底层脚本并预检 Pillow；
  `package-godot.sh` / `package-android.sh` 不再依赖裸 `python`。
  Android TUI 的 debug APK 改写到 `android-debug` / `android-slim-debug`，
  不再覆盖正式 release 目录。NSIS 自动选择项目内最高版本（当前 3.13）。
  本机升级到 Python 3.15.2 / Pillow 13.0.0 / Rust 1.100.1 /
  rustup 1.29.3 / NSIS 3.13，Android `versionCode` 升至 6。

## [0.1.3] - 2026-12-02（Pre-release，待真机验收）

### 发布（Pre-release）
- **GitHub pre-release `v0.1.3`**：Release ID `466378645`，tag 指向
  `c6335b8`，共 5 个资产（Windows 标准 ZIP/NSIS、Android arm64 APK、
  iOS full 无签名 IPA、`SHA256SUMS.txt`）。
  发布地址：
  https://github.com/Nana7mi0721/Imouto-Life-Monochrome/releases/tag/v0.1.3 。
  远端各资产大小与 SHA-256 已逐项复核；公共
  `SHA256SUMS.txt` 下载内容与本地一致。因标记为 pre-release，
  `v0.1.2` 仍为 latest 正式版。

### 发布包（Pre-release）
- **Android 0.1.3**：从当前审计整改后的 master 重打 arm64-v8a 本地候选
  APK，`versionName=0.1.3`、`versionCode=8`。候选 APK 为 107,981,129 B，
  SHA-256
  `46890eddfe4a219c12e93853e539dee56944d69e98ea1ecceab67c084d153d5c`；
  使用 Godot 4.7.2 aggressive 定制模板（引擎
  `12f6a51ec8bf6f99184531d9bee7f5306d20204b526bfab41cb62d741803fe9d`）
  与 `standard-delta` 媒体包构建。当前 `libwolf_gdext.so` 为 2,271,696 B /
  `4c4ee6a3a11cc4e4e3a1f4567da7ff9c570ae92b648e51d99b759884a3dfd40a`。
  本地输出同时包含 `README_ANDROID.txt` 和 `SHA256SUMS.txt`，APK 已随
  `v0.1.3` pre-release 上传。
  APK 的 `screenOrientation=11`（Godot 传感器横屏的 Android
  `userLandscape` 映射）。
  新证书 SHA-256 为 `568b54bb...`，v2/v3、zipalign 与
  `verify-apk --require-so` 通过。旧 `versionCode=4/5/6/7` 候选已作废。
- **Windows 0.1.3**：从当前审计整改后的工作树重打，使用
  `standard-delta` 与 52,120,576 B 的 Godot 4.7.2 aggressive Windows
  定制模板。便携 ZIP 111,513,534 B / SHA-256
  `a0b64eaa19f0537da17d4680eaf7d7f0bb0850d75a3c2cb1fdf2c17a79642409`，
  NSIS 安装包 104,319,622 B / SHA-256
  `b1ec92fa9b222331e99970ed9e4aa31c9d4584946cce0f5d5a036940d2ba397f`。
  `bin/wolf_gdext.dll` 2,448,384 B /
  `955eff78696ca9dd25466fd771e6b2bcf756ab36cc72309a0fc12db5d36d358c`。
  headless 180 帧返回 0，引擎为 `v4.7.2.stable.custom_build`，日志含
  `[build v0.1.3]`。
  首次误用官方模板与未剪枝媒体的整包已作废，不在交付目录保留。
- **iOS 0.1.3 定制模板与 full IPA**：GitHub Actions run `46850229447`
  （提交 `d122fb5`）在 macOS 上重出 aggressive 定制模板、GDExtension、
  Godot 导出与无签名 `xcodebuild`，包含左右横屏传感器配置。新 `ios.zip`
  245,850,988 B / SHA-256
  `12f993260944174118e49cd3866429ac73b8e2dc684392b508ddbc68ed47b8b6`。
  engine-only IPA 随后在 Windows 注入同一份 `standard-delta` Data 与
  `NotoSansCJKsc-Bold.otf`：engine-only IPA 26,556,844 B / SHA-256
  `255784d6d6ea178f356f0261ddf1e2827804b68e8c4672298b74e176a9068116`，
  full IPA 129,732,784 B / SHA-256
  `5f5867dfbbd2dd877be4438d2ffa3e6f3976b95d289437ccf8d8e49be1bb2d6c`。
  `Info.plist` 为 0.1.3 / build 7，iPhone/iPad 均含左右横屏且无竖屏，
  `Data/Save` 仅 `System.sav`，媒体、字体、arm64 可执行权限与 ZIP CRC
  校验通过。full IPA 已随 `v0.1.3` pre-release 上传；engine-only IPA
  仅保留本地，不作为发布资产。尚未做 iOS 真机或模拟器启动验收。
- **Android 签名迁移**：0.1.2 及更早版本的 release keystore 已丢失，0.1.3
  起启用新证书。证书 DN 不变，SHA-256 为
  `568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f`。
  候选包通过 APK Signature Scheme v2/v3 校验，但无法覆盖安装 0.1.2 或更早
  版本；验收后若发布，升级前必须备份存档并卸载旧版。卸载会删除应用私有
  目录中的存档。
- **公开状态**：0.1.3 tag 与误创建的 GitHub Release 已撤下；当前 Releases
  最新可用包仍为 `v0.1.2`。撤下前三个资产各有 1 次下载（共 3 次），该影响
  无法回收；验收完成前不得重新创建 0.1.3 tag/Release 或上传 0.1.3。

### 新增（Added）
- **原版媒体精确差分压缩**：对 manifest 剪枝后的 733 个标准媒体文件启用
  `WOLFDLT1` mode-1 无损 WebP patch（342 个 patch：146 JPEG + 196 PNG），
  媒体包由 100,773,072 B 降至 82,949,312 B（-17.69%），SHA-256
  `8761e6059ba25e1119386913e809829b7a518b8e268d9cc9d89ede4cd8587e57`。
  运行时支持单层 base、尺寸/路径/内存上限与 LRU 逐出后重载。
- **差分打包链路**：新增 `tools/package/delta_media.py`，并为
  `tools/package-android.sh` 增加 `--delta`、`--delta-src` 与
  `standard-delta` profile；`tools/package-godot.sh` 同步支持
  `--delta`、`--delta-src`。APK 内媒体保持可从安装包直接随机读取。
- **打包控制台**：Windows/Android 标准 profile 默认使用剪枝后的
  `standard-delta` 和同一份 `work/out/delta/<version>/media-src`；
  自动使用已构建的 aggressive Windows/Android/iOS 模板，slim 入口不变。
- **Android 安装说明**：生成的 `README_ANDROID.txt` 现在明确提示 0.1.3
  新签名、升级前备份与卸载步骤。

### 修复（Fixed）
- **被当场发现时浴室计时条即时消失**：`CE 249` pc197 只清警戒度 `v154`，
  漏清 `v155/v160` 与 `510..=511` 计时条，原实现要等事件回到卧室才清理。
  宿主现在记录 `v154` 下降沿，在被发现后的下一帧同步关闭浴室计时器并擦除
  `500..=502`、`510..=511`、`520..=521`；场景退出兜底保持不变。
  同时新增「`CE 279` 自清 `v90` 时执行条必须保留」的回归，避免把一次性
  执行条误判为残留。`m22_raid_cleanup` 现有 14 条全部通过。
- **格子进度条残留复发**：并行计时器现覆盖浴室/日夜菜单/厕所/素股与
  deep-night 交互；退出时清理 `500..=503`、`510..=511`、`520..=521`
  三段 HUD 带，并补齐 `v155/v160/v170/v178` 闸门。修复左侧条只有
  `502/503`、没有 `500` 时完全不擦除的问题。
- 读档成功与返回标题时同步 `raid_scene_active`，避免跨会话旧沿造成
  误擦或漏擦。新增 4 条 `m22_raid_cleanup` 回归并通过整仓 Clippy。
- **开局随机称号乱码**：发行用 `DataBase.dat` 的「ランダム肩書」第 2 行
  第 10 格本身写成了 `³ç`（UTF-8 有效字符，解码器无法识别为乱码），
  而开局应显示「帅哥」。数据库加载时修复该已知损坏格，并同步修复旧存档
  `CData 0:12:0/1` 中已保存的同名乱码；新增 `m28_database_text_repair`
  与两条单元回归。

---

## [0.1.2] - 2026-11-22

### 发布（Release）
- **0.1.2 包体重打（2026-11-23）**：Windows 标准/slim、Android 标准/slim
  与 iOS engine/full/slim 全部从提交 `715dbd5` 重新构建，包含“浴室被发现时
  计时条即时清理”修复。九个包的 `SHA256SUMS.txt` 已重算并通过
  `sha256sum -c`，并已作为 GitHub pre-release `v0.1.2` 上传十个资产
  （九包 + `SHA256SUMS.txt`）；`v0.1.0` 仍为 latest 正式版。
- **0.1.2 发行包**：Windows 标准/slim 的 setup 与便携 ZIP、Android 标准/slim
  的 arm64 APK，以及 iOS 标准/slim 的未签名 IPA；命名统一为
  `ImoutoLife-<version>-<platform>-<arch>[-setup][-slim]`，聚合校验和由
  Release 根目录 `SHA256SUMS.txt` 覆盖。三端包已完成本地构建和校验；
  截至 2026-11-23 尚未创建 tag 或上传 GitHub Release。
- **正式版本号**：Rust workspace、Windows 版本资源与 iOS 短版本均为
  `0.1.2`；Android `versionName=0.1.2`、`versionCode=3`，继续使用 0.1.0
  起的同一 release 签名证书，可覆盖升级且不丢存档。

### 新增（Added）
- **iOS 私有构建链路**：新增 iOS 导出预设、arm64 GDExtension 静态库构建、
  GitHub Actions `macos-latest` 无签名 IPA 产出、Windows 侧 `Data`/字体注入
  与 Sideloadly 安装文档。产物命名沿用
  `ImoutoLife-<version>-ios-arm64-unsigned[-slim].ipa`。
- **移动端存档导入/导出**：标题存档页新增横排“导入”“导出”按钮。导出为
  ZIP（`System.sav`、`SaveDataNN.sav`、`manifest.txt`）；导入同时接受 ZIP
  和单个 `.sav`，单个文件先选择系统/槽 1–4，再显示覆盖确认。导入前校验
  路径/格式、自动备份 `Save/`、原子写入并在完成后提示重启。
  - **iOS 系统文件面板**：通过 `wolf-gdext` 的 UIKit 桥接调用
    `UIDocumentPickerViewController`，导入/导出直接进入 iOS「文件」App；
    不再使用 Godot 的应用内文件对话框回退。
  - **iOS 应用信息**：显示名改为“妹！生活 ～单色～”，应用图标改用
    `icon_android.png` 同款素材。
- **Android 系统文件选择器**：导入/导出优先调用系统文档选择器，并增加
  `content://` URI 到 ZIP 构建/读取的桥接；iOS 4.7.2 无原生文件对话框时
  自动回退到应用内选择器，`user://` 仍通过 Files/iTunes 文件共享可见。

### 优化与修复（Fixed）
- **鼠标边沿隔离**：将全局 `mouse_consumed` 改为按位消费，右键取消不再
  连带清掉同帧未消费的左键决定；等待轮询只拿到当前接受的键位，避免并行
  事件互相吞点击或重复触发。
- **读档地图回退**：`220 SaveLoad` 找不到存档地图快照时回退安装
  `SampleMapA` 并写诊断，修复“画面已恢复但没有地图事件运行”的软锁。
- **iOS 标题退出项**：iOS 不允许应用自行退出，标题菜单现在只显示“开始游戏/
  读取存档”，隐藏第三张按钮与命中区，避免选择“退出游戏”后停在最后一帧；
  Windows/Android 仍保留三行菜单与原退出行为。
- **移动端存档安全**：ZIP 导入先限制中央目录条目数、单文件/总解压量和
  解压比，再逐个校验 `.sav`；媒体包 zstd 解码使用索引尺寸上限，避免异常
  压缩数据导致内存失控。
- **原子写入**：新增可覆盖目标的原子替换接口，Windows 使用
  `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`，存档/设置写入不再先删旧文件。
- **iOS 运行稳定性**：文件选择器结果改为线程安全队列，由 Godot 主线程轮询；
  使用 64 MiB 解码纹理缓存上限，并优先加载注入的
  `NotoSansCJKsc-Bold.otf`。
- **打包修复**：NSIS Setup 生成后自动恢复 Medium 完整性，避免
  `Error writing temporary file`；模板构建脚本的 `--check` 不再因
  `set -e` 静默退出。
- 下载页、Windows/Android/iOS 预设和前端版本回退统一到 `0.1.2`；README
  明确官方发行包已包含发行 `Data/` 与干净 `System.sav`。

---

## [0.1.1] - 2026-11-20

### 发布（Release）
- **八个 0.1.1 发行包**：Windows 标准/slim 的 setup 与 zip，Android 标准/slim
  的 arm64 APK，以及 iOS 标准/slim 的 unsigned full IPA；统一放在
  `work/out/dist/release-assets/0.1.1/`；命名统一为
  `ImoutoLife-<version>-<platform>-<arch>[-setup][-slim]`。
- **正式版本号**：Rust workspace 与 Windows 版本资源为 0.1.1，
  Android `versionName=0.1.1`、`versionCode=2`；沿用 0.1.0 的 release 签名
  证书（SHA-256 `ea94042a…4dd653`），支持覆盖升级且不丢存档。
- **真机验证**：OnePlus PJZ110（Android 15 / SDK 35 / arm64-v8a）上完成
  标准包与 slim 包的覆盖安装、冷启动、标题/剧情渲染、后台资源释放与日志检查；
  `media.pak` 留在 APK 内直读，不再复制约 100 MB 到应用数据目录。
  详见 `docs/release/PACKAGING.md` §8.8。

### 新增（Added）
- **公开发布审计收口**：修复 workspace license 继承、原子存档写入、并行输入热区穿透、
  Android 首次启动后台释放与旧资源清理、公开仓个人路径脱敏、Android 粗体测宽回退。
- **媒体包 v2**：`media.pak` 支持逐条 zstd；新增 WebP 重编码 slim 媒体树
  `tools/package/slim_media.py`，标准版与 slim 版共用同一读取路径。
- **Android 直读媒体包**：`media.pak` 以 `media.pak.blob.cfb` 未压缩留在 APK 内，
  通过 Godot `FileAccess` 随机读取，消除约 100 MB 的第二份应用数据占用。
- **发布档与命名**：新增 `[profile.release-dist]`（fat LTO、strip、panic=abort），
  Windows/Android 产物统一为 `ImoutoLife-<version>-<platform>-<arch>[-slim]`。
- **定制 Godot 模板**：新增 2D/GLES3 裁剪模板构建脚本；`lazy-function-tables`
  使 aggressive 模板可删除 3D/XR 类。Windows 模板 52.1 MB，Android arm64
  引擎库 56.3 MB（见 `docs/release/GODOT_TEMPLATE.md`）。

### 优化与修复（Fixed）
- 清理生产源码中的历史过程注释、内部审查编号与未入库本地路径。
- Android 资源清单新增 `media_pak_in_apk` / `media_pak_blob` 字段，并校验媒体包
  在 APK 内以 `STORED` 存放。

---

## [0.1.0] - 2026-11-19

### 新增（Added）
- **Godot 4 混合前端架构**：基于 Godot 4.7.2 + GDExtension (`wolf-gdext`)，实现 1024x576 像素级视口渲染与跨平台窗口管理。
- **Android 支持**：移植 ARM64 目标架构，完成触控交互与移动端适配。
- **全自动发布流水线**：
  - Windows 端便携版 ZIP 与 NSIS 安装包自动化打包脚本 (`tools/package-godot.sh`)。
  - Android 端 release APK 构建与签名流水线 (`tools/package-android.sh`)。
- **现代化增强特性**：
  - 高分辨率与无级视口缩放支持。
  - F2 统计与成就 Overlay、F3 实时运行时 Inspector。
  - F4 消息历史回顾（Message Log）。
  - 多语言 TSV 本地化引擎与 Mod 二进制数据/音频补丁覆盖支持。
  - 原生热键自定义重绑定 (`--hotkeys`)。

### 优化与修复（Fixed）
- **深度代码审查收敛**：完成 BUG-25 至 BUG-48 的全面修复与回归，包括名牌缓存对齐、操作动作门控、夜间点击热区、行动力数字对齐等。
- **输入与事件调度**：完善选项掩码过滤、等待位响应及鼠标点击边界判定。
- **存档一致性**：验证 `.sav` 格式双向无损往返，提供纯净出厂存档模板。

---

## [0.0.7] - M7 模块扩展
- 完成完整英语语言包（TSV 机制）。
- 落地 Database 记录级二进制补丁与两阶段补丁加载管线。
- 新增启动热键覆盖参数。

## [0.0.6] - M6 输入层对等
- 选项字与掩码过滤对齐。
- 原始键码映射闭环。

## [0.0.5] - M5 超越原版特性
- 视口无级缩放与全屏。
- 运行时调试与状态监视界面。
- 文本补丁与 Mod 清单加载。

## [0.0.4] - M4 对等打磨
- HUD 与状态面板相对坐标对齐。
- 设置界面排版与音频语义修正。
- 渲染 Quad 缓存与性能优化。

## [0.0.3] - M3 完整运行时
- 地图事件调度机与自动事件支持。
- 音频混音与音效生命周期管理。

## [0.0.2] - M2 日常切片
- 日常日程流转与基础交互闭环。

## [0.0.1] - M1 启动与数据
- 标题菜单、存档读取、文本编码与解码支持。

## [0.0.0] - M0 基础骨架
- 数据结构解析与工程多模块骨架搭建。
