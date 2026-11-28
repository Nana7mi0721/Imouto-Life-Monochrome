# Imouto-Life-Monochrome (`37955f8`) 全量静态审查、架构整理与性能优化整改报告

> **核实状态（2026-11-28）**：本报告的逐项核实、采纳/否决结论与整改验证见
> [full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md](full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md)。

- **审查基线**：最新提交 `37955f8cc10e62c2ef1a5cb45a40ff4348737df6`（在 `adac9c3` 基础上新增了 `raid_cleanup.rs` 双层清理与 `db.rs` 「帅哥」乱码修复 `m28_database_text_repair`）
- **审查范围**：全仓 **90 个生产源码文件（94,307 行，其中代码 75,611 行、注释 14,254 行占 15.9%、空行 4,442 行）**（9 个 Rust crate + `godot/scripts/`），只读静态审查。
- **核心约束**：所有整改措施均确保**不与历史已修复项冲突、不破坏对原版游戏的额外功能与操作优化、不改动已验证 UI 锚点、不导致旧问题复发**。

---

## 一、最新提交 (`adac9c3 -> 37955f8`) 专项复核

### 1.1 `raid_cleanup.rs` 进度条即时清理复核（基本闭环，留 1 处小缺口可补齐）
- **已确认正确落地**：
  - `RAID_SCENE_EVENTS` 已扩展至 `&[249, 256, 259, 295, 298]` 并纳入夜间 `NIGHT_INTERACTION_VAR = 100`；
  - `RAID_GATE_VARS` 已补齐全部 8 个变量、`RAID_BANDS` 已分段覆盖 `500..=503 / 510..=511 / 520..=521`、单槽 `get(500)` 守卫 Bug 已修正为 `(start..=end).any(...)`；
  - `AutoEvents::raid_gate_mask` 与 `reset_raid_hud_state()` 已接入 `reset_to_title()`（`game.rs:2748`）与 `220 SaveLoad`（`game.rs:5369`），`BIT_V154` 下降沿会立即联动清 `v155/v160` 并擦 `500..=502 / 510..=511 / 520..=521`。
- **可顺手补齐的 1 处边界（P2）**：
  - `crates/wolf-game/src/raid_cleanup.rs:122-135` 的即时层目前仅判断 `dropped & BIT_V154 != 0`。对于 `CE 249` 后续分支单独清零 `v155`（`pc=1954/3097/3232`）或其它场景单独清零 `v90/v91/v92/v160/v170/v178` 的情况，若对应并行计时器正停在 `Wait` 中途被 `auto_events.sync()` 停掉，槽位仍会留到场景退出才擦。
  - **补丁**：在 `raid_cleanup.rs:135` 紧接着补 3 条位判定（`v90|v91 -> 500..=501`、`v92 -> 502..=503`、`v155|v160|v170|v178 -> 510..=511`），即可实现全量 8 闸门零延迟清理。

### 1.2 `db.rs`「帅哥」乱码修复复核（安全无冲突）
- `crates/wolf-game/src/db.rs:64-77, 685-691, 949-996` 与 `m28_database_text_repair.rs` 对 `DataBase` `25:1:9` 及旧存档 `CData 0:12:0/1` 的 `\u{00B3}\u{00E7}` 定点修复边界严密（精确匹配、保留尾随空格、越界即返回、不伤 mod），**无回归风险**。

---

## 二、代码结构重构：高内聚、低耦合与 Agent 可读性蓝图

### 2.1 生产代码规模量化诊断（`37955f8`，90 文件 / 94,307 行）
剔除纯查表文件 `crates/wolf-format/src/gbk.rs`（21,862 行）后，复杂度高度集中在 **4 个超级单体文件**，单文件混杂 5~9 个子系统，增加后续 Agent 检索上下文与误改耦合代码的概率：

| 文件 | 总行数 | 代码行 | 注释行 (占比) | 核心结构问题 |
| --- | ---: | ---: | ---: | --- |
| `crates/wolf-game/src/game.rs` | **9,001** | 6,358 | 2,217 (25.9%) | 单一 `impl Game` 块超 4,580 行，混杂主循环、输入消费、气泡布局、存档网格、顶栏/侧栏、文本缓存、地图切换 9 大职责；外加 `GameHost`（~1,135 行）与内联单测（~1,960 行） |
| `crates/wolf-vm/src/exec.rs` | **6,456** | 4,991 | 1,167 (19.0%) | VM 调度器、块栈控制流、变量求值与全部 opcode 执行堆叠在同一文件 |
| `godot/scripts/GameView.gd` | **4,696** | 3,859 | 437 (10.2%) | 单脚本承载主循环、输入/触控、混合批绘制、音频、模态窗、DPI/全屏、Android 异步释放、三端存档导入导出 |
| `crates/wolf-game/src/picture.rs` | **4,074** | 2,825 | 1,041 (26.9%) | 图元状态、淡入淡出、呼吸/震动动画、窗口盒计算与批操作混排 |
| `crates/wolf-gdext/src/lib.rs` | **1,695** | 1,304 | 265 (16.9%) | GDExtension 入口、每帧封包序列化与 Windows `unsafe` 标题栏图标逻辑混排 |

### 2.2 低风险模块化拆分蓝图（零行为变化、不改对外 API 与 UI 锚点）
1. **阶段 A：`crates/wolf-game/src/game.rs` → `game/` 子模块**
   - `game/mod.rs`（~900 行）：`Game` 结构体与 `new()`/`boot()`/`frame()` 主干编排；
   - `game/host.rs`（~1,200 行）：`GameHost` 与 `PictureVars`/`PictureCells`/`PictureColours`；
   - `game/input.rs`（~1,000 行）：`handle_action_key_input`、`handle_choice_input`、`apply_wheel`、`settle_pending_mouse`、`story_input_locked`；
   - `game/balloon.rs`（~800 行）：气泡/人名牌尺寸偏移、`TextQuadCache`、`text_quads()`；
   - `game/save_ui.rs`（~600 行）：存档网格光标/高亮（`12051 + 20*row`）、`SaveSummary` 缓存；
   - `game/hud.rs`（~600 行）：顶栏行动力几何遮挡、侧边栏双三角把手与热区；
   - `game/tests.rs`（~1,960 行）：迁出内联 `#[cfg(test)]`。
2. **阶段 B：`godot/scripts/GameView.gd` → 静态工具脚本（沿用现有 `WolfTextScript`/`WolfKeysLib` 模式，零节点树改动）**
   - `SaveTransfer.gd`（~1,100 行）：ZIP 限额校验、`validate_save_bytes`、Android SAF 与 iOS 选择器轮询；
   - `AndroidStaging.gd`（~500 行）：后台资源释放线程与清单校验；
   - `AudioBridge.gd`（~350 行）：BGM/BGS/SE 播放池、`media.pak` 加载与 LRU 缓存；
   - `WindowControl.gd`（~350 行）：F11 全屏、窗口记忆、Windows 图标与移动端显示参数。
3. **阶段 C：`exec.rs` 与 `wolf-gdext/src/lib.rs` 解耦**
   - `exec/` → `mod.rs`（调度主干）+ `ops_var.rs`（`121/122/124/250`）+ `ops_flow.rs`（`111/170..179/210..213/401/499`）+ `ops_media.rs`（`140/150/160..162/290`）；
   - `wolf-gdext/src/` → 拆出 `packet.rs`（`FramePacket` 序列化）与 `win_icon.rs`（隔离 Windows `unsafe` 调用）。

---

## 三、注释治理：清理过时与冗余注释，仅保留约束注释

### 3.1 `37955f8` 源码中已定位的过时/误导性注释（11 处实锤）
全仓生产注释共 **14,254 行（15.9%）**，核心模块密度达 **25.9%~26.9%**。以下注释**直接与项目最新现状矛盾**，最易误导后续 Agent：

| 文件与精确行号 | 过时注释原文片段 | 冲突说明与清理方式 |
| --- | --- | --- |
| `crates/wolf-game/src/game.rs:3779` | `Tenths UI blocks (save-slot rows) keep the real face advance` | `HANDOFF_M0.md` §11.3 已确认删除 `tenths UI` 机制，现按 `12xxx` 槽号区分布局与字重；**改写为现行规则** |
| `crates/wolf-game/src/game.rs:3843` | `...half-leading lift alone predicts; tenths UI...` | 同上，删除已废弃 `tenths UI` 术语 |
| `crates/wolf-game/src/game.rs:3915` | `Tenths UI blocks (save-slot data/time/name rows) match the retail` | 同上，改为 `Save-grid rows (12xxx slots)` |
| `crates/wolf-game/src/game.rs:6123` | `shift/shake and the tenths UI block scale.` | 同上，删除 `and the tenths UI block scale` |
| `crates/wolf-game/src/atlas.rs:145` | `400 for the tenths UI labels` | 改为 `400 for regular UI labels (12xxx save-grid slots)` |
| `crates/wolf-game/src/picture.rs:1753` | `...native size, plus the tenths UI` | 删除已废弃的 `plus the tenths UI` |
| `crates/wolf-game/src/textpic.rs:128` | `Tenths UI blocks (save-slot...` | 改为 `Save-grid rows (12xxx)` |
| `crates/wolf-render/src/text.rs:178` | `400 is used by the tenths save-slot labels.` | 改为 `400 is used by regular save-grid labels.` |
| `crates/wolf-game/src/auto_events.rs:29` | `The previous port excluded it as a "dead title variant"...` | 历史考古叙事，删除；仅保留 `CE43` 上升沿 + 光标变更重放约束 |
| `crates/wolf-game/src/textpic.rs:46` | `dropped with a TODO rather than guessed at.` | 移除陈旧 `TODO`，明确当前支持的转义集与丢弃契约 |
| `crates/wolf-audio/src/engine.rs:183` | `...produced an audible retrigger (BUG-17)` | 去掉裸编号 `BUG-17`，保留“同曲重播仅调音量不重头起播”约束 |

*(注：`crates/wolf-vm/src/exec.rs:2223` 的 `in tenths of a degree` 指 0.1 度角度单位，属正确物理量说明，应保留。)*

### 3.2 注释规范（建议同步写入 `AGENTS.md`）
- **仅保留约束型注释**：① 不可违背的调用顺序（如 `raid_cleanup` 必须在 `auto_events.sync()` 前）；② 原版 WOLF 字节码/编码硬边界（如 `Op122` 掩码 `0xFF00`、CP932 否决止于 `U+FF64`、安全 `unsafe` 不变量）；③ 平台 OS 约束（iOS 禁止自退出、Android `.cfb` 不压缩）。
- **删除三类噪声**：复述代码行为的翻译注释、10~20 行历史排障日记（应留在 `docs/reviews/`）、旧编号（`BUG-xx` / `T12` / `previous port`）与已下线机制描述（`tenths`）。

---

## 四、三端（Windows / Android / iOS）隐藏漏洞与游玩体验排查

| 编号 | 级别 | 影响平台 | 精确位置 | 根因与游玩影响 | 无冲突修复措施 |
| --- | --- | --- | --- | --- | --- |
| **BUG-N1** | **P1** | **三端通用** | `godot/scripts/GameView.gd:3360-3362, 3432` | **混合模式（`has_blends == true`）下顶栏行动力条 `ap` 被绘制两次**：第 `3362` 行已将 `ap` 按 `z=230` 插入 `items` 并随批次绘制；第 `3432` 行又调 `_append_action_bar_and_overlays(batches, overlays, packet.get("ap", {}))` 把同一个 `ap` 挂到最末批次在所有图层之上再画一遍。若此时存在 `z > 230` 的高层遮罩/窗口，行动力条会**穿透高层 UI 或产生重影** | 在 `has_blends == true` 分支中，让 `ap` 仅走 `z=230` 的单一 `blend=0` 批次路径，移除第 `3432` 行向最末批次重复塞入 `ap` 的逻辑（保留 `overlays` 在最末 `blend=0` 批次） |
| **BUG-N2** | **P2** | **Android / iOS 显著，Win 次之** | `godot/scripts/GameView.gd:934-945` | **模态弹窗打开期间每帧 60Hz 空转重绘**：`modal_open` 时 `_physics_process` 仍每帧复制过滤 `held_sprites` 并无条件调用 `queue_redraw()`，停留在存档/导出确认弹窗时移动端仍满帧重绘全屏，造成无谓发热耗电 | 仅在进入模态态首帧执行一次 `_without_runtime_cursor()` + `queue_redraw()`，后续静止模态帧直接 `return` |
| **BUG-N3** | **P2** | **Android / iOS** | `godot/scripts/GameView.gd:2926-2928` | **移动端切后台/锁屏未暂停 BGM/BGS**：`NOTIFICATION_APPLICATION_PAUSED` 只保存设置和清按键，未置 `stream_paused = true`，部分移动设备切后台或锁屏后仍继续播放游戏音乐 | 在 `NOTIFICATION_APPLICATION_PAUSED` 暂停 `bgm_player`/`bgs_player`，在 `NOTIFICATION_APPLICATION_RESUMED` / `FOCUS_IN` 恢复（不重新 `play()`，不触发重头播放） |
| **BUG-N4** | **P2** | **Android / iOS** | `godot/scripts/GameView.gd:3764-3838` | **音频缓存为纯 FIFO 而非 LRU + 主线程同步解码**：命中 `audio_cache` 时未将 `path` 移至 `audio_cache_order` 队尾，高频系统音效（`[SE]Cursor`/`[SE]Enter`）会被淘汰后反复在物理帧主线程同步解压（`read_media` + `load_from_buffer`），低端 Android 易掉帧 | 命中 `audio_cache` 时将 `path` 移至队尾升级为真 LRU，并对短 SE（`< 64 KB`）免淘汰 |
| **BUG-N5** | **P2** | **三端通用** | `crates/wolf-game/src/game.rs:6868-6896` | **键盘或 `125` 自动键已满足 `123` 轮询时仍吞掉同帧鼠标位**：`base \| self.mouse_key_bits(...)` 无条件求值右侧，按住方向键同时点击鼠标时，虽返回方向键码但仍把 `key::OK` 写入 `mouse_consumed_bits`，偶发丢点击 | 先求值 `code_for(base \| auto, query, banned_bits)`，非 `0` 时直接短路返回，不调用 `mouse_key_bits()` |
| **BUG-N6** | **P2** | **三端通用** | `crates/wolf-game/src/raid_cleanup.rs:122-135` | **即时层仅覆盖 `BIT_V154`**：其余 7 个闸门单独归零时需等场景退出才擦除对应槽位 | 补齐 `v90\|v91`、`v92`、`v155\|v160\|v170\|v178` 三条即时下降沿擦除 |

---

## 五、60Hz 游戏性能管线梳理与优化方案

### 5.1 端到端单帧性能瓶颈
1. **FFI 每帧过度封包（`crates/wolf-gdext/src/lib.rs:650-860`）**：即使画面完全静止，60Hz 每帧仍构建 **50~100+ 个 `VarDictionary`**，并对 `game.diagnostics.iter().take(20)` 无条件执行 **20 次 `format!` + `GString` 堆分配**（`lib.rs:803-808`）。
2. **静态帧无条件全屏重绘（`GameView.gd:1043`）**：AVG/养成类玩法超过 **75% 的帧无视觉变化**，但当前每帧都 `queue_redraw()` 并在 `_draw()` 中二次包装字典 + 调用 GDScript `sort_custom(_draw_item_before)`（`GameView.gd:3349-3368`）。
3. **图集全量上传（`GameView.gd:3890-3924`）**：图集只要新增 1 张小图，`_sync_atlas()` 就通过 `wolf.atlas_pixels()` 跨 FFI 拷贝整张 RGBA8（可达 8~16 MiB）并整张 `atlas_texture.update(image)` 上传 GPU。
4. **冻结帧按物理分辨率同步 GPU 读回（`GameView.gd:3870-3884`）**：移动端高分屏（2400×1080+）下 `161` 冻结帧整屏读回并上传为超大 `frozen_texture`，远超 `1024×576` 逻辑分辨率。

### 5.2 高收益、零风险优化清单
1. **[Opt-1 / 极高收益] 静态帧脏标记跳过 FFI 重建与 `queue_redraw()`**：Rust 侧汇总渲染状态签名（图片/文本/叠加层/选项/光标/行动力/图集 revision）；无变化且无音效/冻结请求时返回 `unchanged: true`，Godot 端直接复用上帧数据且跳过重绘，预计降低移动端 60%~80% 静态帧 CPU/GPU 功耗。
2. **[Opt-2 / 高收益] `diagnostics` 改为按需拉取**：移出 `WolfGame::frame()` 热路径，改由独立方法 `wolf.diagnostics_snapshot()` 在首帧/报错/调试模式时调用，每帧立刻省去 20 次字符串格式化与 FFI 分配。
3. **[Opt-3 / 高收益] Rust 侧预排序 + GDScript 双指针线性归并**：`sprites` 与 `texts` 在 Rust 侧按 `(z, seq)` 排好序输出，Godot `_draw()` 直接双指针线性归并绘制（$O(N)$），彻底消除每帧临时字典数组与 GDScript `sort_custom` 回调。
4. **[Opt-4 / 中高收益] `Atlas` 增量脏矩形上传**：记录本帧新增条目的 `dirty_rects`，图集未扩容且脏面积 `< 25%` 时仅传局部区域，缓解切场景与首次打开新菜单时的主线程尖峰。
5. **[Opt-5 / 移动端专项] 冻结帧缩放到逻辑分辨率**：`_capture_frozen_frame()` 若物理视口大于 `1024×576`，先 `resize(1024, 576, Image.INTERPOLATE_BILINEAR)` 再更新 `frozen_texture`，显存与上传耗时降至约 1/4。

---

## 六、零冲突护栏与推荐实施顺序

| 阶段 | 纳入项 | 不可触碰的历史契约与必跑门禁 |
| --- | --- | --- |
| **Wave 1（缺陷清零）** | `BUG-N1`（混合模式 `ap` 去重）、`BUG-N5`（`key_code` 短路）、`BUG-N6`（补齐 7 闸门即时擦除） | 保持 `mouse_consumed_bits` 单消费者与按位消费契约；保持 `z=230` 顶栏遮挡判定；跑 `m16_parallel_input`、`m22_raid_cleanup`、`m19_balloon_ui` |
| **Wave 2（性能与三端体验）** | `BUG-N2/N3/N4` + `Opt-1..Opt-5`（静态帧跳过、惰性 `diagnostics`、Rust 预排序、图集增量上传、冻结帧缩放） | 任意呼吸/淡出/震动/输入边沿必须置 `unchanged = false`；暂停恢复仅用 `stream_paused` 不重播；跑 `m19_picture_motion`、`m14_visual_regression`、`smoke-godot.sh`、`android_staging_async.gd`、`save_transfer.gd` |
| **Wave 3（结构与注释治理）** | 拆解 `game.rs` / `GameView.gd` / `exec.rs` / `wolf-gdext/src/lib.rs` + 清理 11 处过时注释 + 写入 `AGENTS.md` | 纯物理拆分不改常量/热区/锚点；保留 `Op122 0xFF00`、`U+FF64` 等约束注释；每步独立过 `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与离线/实数据回归 |
