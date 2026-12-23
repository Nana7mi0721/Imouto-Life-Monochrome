# 37955f8 全量审计核实与整改报告

- **核实基线**：`37955f8cc10e62c2ef1a5cb45a40ff4348737df6`
- **核实对象**：`docs/reviews/full_audit_refactor_and_perf_report_37955f8.md`
- **结论**：报告中的 6 个运行时缺陷中，`BUG-N1..N5` 全部属实并已修复；
  `BUG-N6` 的 `v90/v91/v92` 部分与已验证契约冲突，未采纳；计时器组
  `v155/v160/v170/v178` 的即时清理以更保守的“整组归零”方式落地。
  11 处过时注释已清理；`Opt-2`、`Opt-5` 已落地，`Opt-1/3/4` 与
  大型文件拆分作为后续独立里程碑。

## 1. 逐项核实

| 报告项 | 核实结果 | 处理 |
| --- | --- | --- |
| **BUG-N1** 混合 blend 路径 `ap` 重复绘制 | 属实：`_draw()` 已把 `ap` 作为 z=230 item，随后又把同一个 `ap` 挂到最末批次 | 已修：`ap` 只走 z=230 item；末批次只承载 overlays |
| **BUG-N2** 模态窗每帧空转重绘 | 属实：`modal_open` 分支每帧过滤 sprites + `queue_redraw()` | 已修：首帧隐藏运行时指针，静止模态帧直接 return；关闭时复位并重绘 |
| **BUG-N3** 移动端后台不暂停 BGM/BGS | 属实：`APPLICATION_PAUSED` 未触碰音频播放器 | 已修：暂停/恢复用 `stream_paused`，不重播、不改曲目/音量 |
| **BUG-N4** 音频缓存 FIFO + 主线程重复解码 | 属实：命中不移动队尾 | 已修：真 LRU；记录解码前 payload 大小；短 SE 优先保留但有硬上限 |
| **BUG-N5** 键盘满足 poll 时仍消费鼠标位 | 属实：`key_code`/`key_code_auto` 无条件调用 `mouse_key_bits` | 已修：键盘/`125` 自动键先短路；新增 2 条回归测试 |
| **BUG-N6** 仅 `v154` 即时清计时条 | **部分属实，报告建议不能全采纳** | 见 §2.2：`v90/v91/v92` 否决；计时器组按整组归零落地 |
| **注释 11 处过时/误导** | 属实 | 全部清理；`AGENTS.md` 增加注释治理约定 |
| **Opt-2 诊断热路径** | 属实：每帧 20 次 `format!` + `GString` | 已修：按 `(条目数, 计数和)` 签名缓存；packet 仍返回完整缓存数组 |
| **Opt-5 冻结帧缩放** | 属实：高 DPI 下按物理分辨率读回 | 已修：大于 1024x576 时先双线性缩放到逻辑分辨率，小视口不放大 |
| **Opt-1/3/4** | 报告方向成立 | 本轮未做；原因见 §4 |
| **Wave 3 大型文件拆分** | 方向成立，但风险与工作量独立 | 本轮未做；原因见 §4 |

## 2. 修复细节

### 2.1 Godot 前端（`godot/scripts/GameView.gd`）

- **N1**：覆盖层批次辅助函数改为只接收 overlays（后更名为
  `_append_overlay_batch()`）；混合 blend
  路径中行动力条只保留 z=230 的 item，因此 z>230 的高层遮罩仍能正常遮挡，
  不会出现穿透或重影。
- **N2**：新增 `_modal_cursor_hidden`。模态首帧执行一次
  `_without_runtime_cursor()` + `_update_mouse_cursor()` + `queue_redraw()`；
  后续静止模态帧不再复制/过滤 sprites，也不再 60 Hz 重绘基础层。`_close_modal()`
  复位状态并重绘。
- **N3**：新增 `_pause_audio_for_background()` /
  `_resume_audio_after_background()`；`NOTIFICATION_APPLICATION_PAUSED` 暂停
  BGM/BGS，`APPLICATION_RESUMED` / `FOCUS_IN` 原位恢复。
- **N4**：缓存命中 move-to-end；新增 `audio_cache_sizes` 记录解码前 payload
  大小；淘汰时优先选择较大的非在用条目，短 SE 只在没有更大候选或全部为短
  SE 时按 LRU 淘汰，缓存仍以 64 条为硬上限。
- **Opt-5**：冻结帧在物理视口大于逻辑分辨率时先 `Image.resize(1024, 576,
  INTERPOLATE_BILINEAR)`，再更新/创建 `frozen_texture`。

同步更新 `godot/tests/smoke.gd`：不再期待 `ap` 被塞进末批次，改为断言
overlays 使用正常 blend，且任何 blend 批次的 `ap` 都为空。

### 2.2 Rust 输入与计时条清理

- **N5**：`GameHost::key_code` 与 `key_code_auto` 现在先对
  `base | auto` 求 `code_for`；非 0 直接返回，只有键盘/自动键未满足时才调用
  `mouse_key_bits`。保持 `mouse_consumed_bits` 的单消费者按位消费契约。
- **N6 否决项**：`CE279` pc84..89 在一次性执行条动画结束后自清 `v90`，但
  `500/501` 按原版语义要留到场景结束；`m22_raid_cleanup` 的
  `execution_bar_survives_its_own_v90_clear` 已锁死该边界。因此
  `v90|v91 -> 500..=501`、`v92 -> 502..=503` **不采纳**。
- **N6 采纳项**：真实 `CE249` pc1954 单独清 `v155`，附近没有擦
  `510..=511`；pc3097/3098/3099 与 pc3232/3234 则先擦再清。为了避免
  `CE274/273/294/299` 在 Wait 中被外部清闸门后留下格子条，新增：
  **当 `v155/v160/v170/v178` 整组从非零降到全零时，立即擦 `510..=511`**。
  单个计时器结束、仍有兄弟计时器运行时不清，避免把仍在使用的共享条带
  闪掉。
- 新增 `crates/wolf-game/tests/audit_37955f8_runtime.rs`：
  2 条 N5 键盘/自动键回归 + 2 条计时器组即时清理回归。

### 2.3 注释治理

清理报告中列出的 11 处生产注释：

- `game.rs` 4 处 `tenths UI` -> `12xxx save-grid`；
- `atlas.rs`、`picture.rs`、`textpic.rs`、`wolf-render/src/text.rs` 的
  过时字重/布局说明；
- `auto_events.rs` 的 `previous port` 历史叙事；
- `textpic.rs` 的陈旧 `TODO`；
- `wolf-audio/src/engine.rs` 的裸 `BUG-17` 编号。

`AGENTS.md` 已加入“只保留约束型注释，历史细节留在 docs/reviews”的约定。

### 2.4 性能

- **Opt-2**：`WolfGame` 新增 `diagnostics_cache` 与
  `diagnostics_signature`。诊断只增不减，`(len, counts_sum)` 可可靠判断
  是否变化；未变化时复用上一帧的 `Array<GString>`，仍每帧写入 packet，
  因此现有 Godot 测试/读档诊断路径不变。
- **Opt-5**：见 §2.1。
- **未做**：`Opt-1` 静态帧脏标记需要贯穿 Screen/Message/Text/Atlas 的
  渲染 revision，属于独立重构；`Opt-3` 的 Rust 预排序 + GDScript 双指针
  归并会改动 FFI 数组契约；`Opt-4` 的局部图集上传在 Godot
  `ImageTexture`/`RenderingServer` 当前接口下没有安全的子区域更新路径。
  这三项不以“看起来更快”为由硬改，留待专项性能里程碑。

## 3. 打包小程序

新增仿姊妹作 `release_tui.py` 的 `tools/package_tui.py`（仅 Python 3.9+
标准库）与 Windows 双击入口 `tools/package_tui.bat`：

- 交互菜单 + 非交互 `--profile`；
- profile：`cli`、`playable`、`godot`、`godot-slim`、`android`、
  `android-slim`、`ios`、`ios-inject`、`windows-all`、`all`、`verify`；
- 统一调用现有 `tools/package*.sh`，日志 tee 到
  `work/out/package-logs/`；
- `--dry-run` 做预检/计划，`--verify` 检查 PE/ZIP 头、大小与
  `checksums.txt`/`SHA256SUMS.txt`；
- 自动发现 Godot 4.7.2 并注入 `GODOT_BIN`，不保存密钥/口令，不启动游戏窗口。

使用说明见 `docs/release/PACKAGE_TUI.md`。

## 4. 验证与已知边界

已执行：

- `cargo fmt --all -- --check`：通过
- `cargo clippy -q --workspace --all-targets -- -D warnings`：通过
- `WOLF_DATA_ROOT="$PWD/work/__no_data__" cargo test -q --workspace`：exit 0
- 实数据定向：
  `audit_37955f8_runtime` 4/4、`m16_parallel_input` 5/5、
  `m22_raid_cleanup` 14/14、`m28_database_text_repair` 3/3、
  `m19_picture_motion` 14/14、`m19_balloon_ui` 1/1
- `wolf-cli verify --root work/Data`：PASS 64 / 1 pending
- `wolf-cli verify --wolf .../Data.wolf`：PASS 72 / 1361/1361 bytes equal
- `bash tools/smoke-godot.sh`（Godot 4.7.2 headless）：exit 0，
  P0 `pictures=4 sprites=4`
- `python tools/package_tui.py --list`、各 profile `--dry-run`：通过
- `python tools/package_tui.py --profile cli --yes --verify --no-pause`：
  实际构建 0.1.2 诊断 CLI 包，3 个产物 + 3 条 checksum 全部通过

已知边界：

1. 本机 `work/Data` 存在时，直接跑 `cargo test -q --workspace` 会命中
   `m17_ui_regressions::night_message_click_is_not_eaten_by_parallel_pollers`
   失败（22/23）。该失败在 `adac9c3`/`715dbd5` 的进度日志中已记录为
   数据库/事件夹具漂移；本轮定向测试和其余数据回归通过，未新增失败。
   另以 `WOLF_DATA_ROOT="$PWD/work/Data"` 跑 `wolf-game --lib` 时 379/385：6 条为
   既有本地存档/BGM/鼠标测试差异；其中
   `a_mouse_press_reaches_both_key_polls` 在第一次 `key_code` 已消费 OK 后
   仍期待 `key_code_auto` 读到同一鼠标沿，与现有单消费者契约冲突，不是
   本轮 N5 引入（N5 仅在键盘/自动键已满足时跳过鼠标消费）。
2. 本轮没有拆分 `game.rs` / `GameView.gd` / `exec.rs` / `wolf-gdext`。
   这些改动需要单独的行为等价基线与逐文件 owner，不能与缺陷修复混在一起。
3. `godot/project.godot` 在本次工作开始前已有用户未提交修改，本轮没有触碰。

## 5. 变更文件

- `godot/scripts/GameView.gd`
- `godot/tests/smoke.gd`
- `crates/wolf-game/src/game.rs`
- `crates/wolf-game/src/raid_cleanup.rs`
- `crates/wolf-game/tests/audit_37955f8_runtime.rs`（新增）
- `crates/wolf-gdext/src/lib.rs`
- `crates/wolf-game/src/atlas.rs`
- `crates/wolf-game/src/picture.rs`
- `crates/wolf-game/src/textpic.rs`
- `crates/wolf-game/src/auto_events.rs`
- `crates/wolf-render/src/text.rs`
- `crates/wolf-audio/src/engine.rs`
- `AGENTS.md`
- `tools/package_tui.py`、`tools/package_tui.bat`（新增）
- `docs/release/PACKAGE_TUI.md`（新增）
- `docs/reviews/full_audit_refactor_and_perf_report_37955f8_FIX_REPORT.md`（本文件）

## 6. 后续低优先级清理（2026-11-28）

复核意见中的两条 Low 项均已落地：

- 删除 `_BlendBatch.ap` 死字段，以及批次构造、复用和回池路径上的
  `ap` 赋值；覆盖层辅助函数同步更名为 `_append_overlay_batch()`。
  `smoke.gd` 移除 `batch["ap"]` 断言，改为校验覆盖层批次始终为空
  `items`。
- `wolf-gdext` 的诊断数组继续共享缓存，以保留签名未变时的零分配路径；
  在 `packet.set("diagnostics", ...)` 处明确写入 GDScript 只读约束，
  禁止前端 `append`/`clear` 反向修改 Rust 缓存。

验证：`cargo fmt --all -- --check`、`cargo clippy -q -p wolf-gdext
--all-targets -- -D warnings`、完整 `bash tools/smoke-godot.sh` 均通过；
Godot 4.7.2 smoke 输出 `overlay_normal_batch=ok`、P0
`pictures=4 sprites=4`，其余 UI/输入/存档路径全部通过。
