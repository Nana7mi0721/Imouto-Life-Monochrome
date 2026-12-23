# M8 — 新增前端 UI/UX（Backlog / 快捷栏 / 显示辅助 / 隐藏与长按 / 存档回退）

- **完成日期**：2026-12-09（验收修补 2026-12-10）
- **规格来源**：`docs/plans/new_features_ui_ux_design_spec.md`
- **路线图来源**：`docs/plans/code_review_167841a8_and_creative_optimization_roadmap.md`
- **基线提交**：`167841a8`

## 1. 交付范围

| 模块 | 文件 | 说明 |
| :--- | :--- | :--- |
| Backlog | `godot/scripts/BacklogOverlay.gd` | 200 条上限、默认到底、滚轮/拖拽/键鼠/触控关闭、打开时冻结 runtime |
| 会话镜像 | `godot/scripts/GameView.gd` `_backlog_mirror` | 运行时 transcript 读档会清空；前端保留旧场景行，跨读档可回看 |
| 移动快捷栏 | `godot/scripts/QuickDock.gd` | 收起耳片 52×32、热区 60×44、展开 5 按钮 + 收起、3 秒淡出、6 秒自动收起 |
| 显示与辅助 | `godot/scripts/QuickSettingsPanel.gd` | 5 行有效设置：护眼、缩放、自动存档槽、触控栏/记住窗口、静止降帧 |
| 配置 | `godot/scripts/FrontendConfig.gd` | `user://frontend.cfg`，不写入游戏存档 |
| 护眼滤镜 | `godot/shaders/display_filter.gdshader`、`DisplayFilterLayer.gd` | 纯乘法染色，黑线保持 `0*k=0` |
| 触控反馈 | `godot/scripts/TouchFeedback.gd` | 双环涟漪 160ms×3、快进角标、隐藏提示 1.2s |
| 隐藏 UI | `GameView._enter_hide_ui()` | 隐藏文本/行动力/消息窗，保留背景与立绘；任意按压退出并消费 |
| 长按快进 | `GameView._update_hold_skip()` | 单指 0.38s / 移动 <24px，注入 WOLF Ctrl (117)；松手不触发点击 |
| 安全区 | `GameView._update_safe_insets()` | `get_display_safe_area()` → 1024×576；桌面最小边距 12/10 |
| `.prev` 回退 | `crates/wolf-game/src/savegame.rs`、`wolf-gdext` | 写前备份可解析旧槽；失败弹窗恢复；启动读档自动尝试 `.prev` |
| `media-raw` | `crates/wolf-game/src/bin/media-raw.rs` | 固定 worker 池（≤8）并行解码，错误按 manifest 顺序上报 |

## 2. 层级与输入互斥

`CanvasItem.z_index` 上限 `±4096`，实际层级：

| 层 | z |
| :--- | :---: |
| 护眼滤镜 | 1000 |
| 触控反馈 | 1100 |
| 快捷栏 | 1200 |
| Backlog | 1300 |
| 显示与辅助 | 1400 |
| 模态/Toast | 1500 |

打开 Backlog/设置时 `_physics_process` 不调用 `wolf.frame()`；快捷栏只在移动端、非标题/存档/子菜单/模态/隐藏 UI 时可用。关闭浮层后设置 1 帧释放保护，防止关闭点击推进台词。

## 3. 验证记录

- `cargo test -q -p wolf-game --lib`：389 passed（含 3 个 `.prev` 测试）。
- `cargo test -q -p wolf-gdext`：3 passed。
- `cargo clippy -q -p wolf-game -p wolf-gdext --all-targets -- -D warnings`：通过。
- `godot/tests/frontend_ui.gd`：`failures=0`；新增验收修补断言（分段描边、关闭按钮悬停/右键/双指、桌面隐藏提示、快捷栏隐藏模式与抬手消费、会话镜像重复台词/200 条滚动窗口、隐藏 UI 释放保护、设置面板互斥）。
- `godot/tests/backlog_overlay.gd`：`failures=0`。
- `godot/tests/frontend_integration.gd`：`failures=0`。
- `godot/tests/frontend_touch_routing.gd`：`failures=0`。
- `bash tools/smoke-godot.sh`：exit 0，`pictures=4 sprites=4` 基线保持。
- `WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify`：PASS 64 / 1 SKIP。

### 3.1 2026-12-10 验收修补

基于验收报告（本地留存，未入库：`code_review_f6881207_m8_ui_ux_acceptance_report.md`；修复落点见
`docs/reviews/code_review_f6881207_m8_ui_ux_FIX_REPORT.md`）完成 7 项定点修复：

- `QuickSettingsPanel`：激活分段改粗体无描边；关闭按钮 18px Bold 居中并悬停高亮；补齐右键与双指轻点关闭。
- `TouchFeedback`：桌面隐藏 UI 恢复提示恢复计时与绘制。
- `QuickDock`：隐藏模式热区失效；`set_mode()` 切换隐藏时立即收起；展开态触控按下/拖动/抬手完整消费。
- `GameView`：设置面板拒绝标题页/存档页/子菜单/隐藏 UI；Backlog 镜像改用 transcript 后缀/前缀重叠增量，连续相同台词与 200 条滚动不丢行；退出隐藏 UI 设置释放保护。

完整验证与边界见 `docs/reviews/code_review_f6881207_m8_ui_ux_FIX_REPORT.md`。

## 4. 已知边界

- 真机刘海/挖孔/Home Bar 的实际数值、Android GLES3 / iOS Metal 的滤镜观感仍需实机确认。
- “仅跳过已读”没有读历史后端，设置面板不显示该行。
- 画面缩放默认“锐利”以保持既有 nearest 与 Rust capture 基线；“柔和”为玩家可选项。
- 默认自动存档槽仍为 1；可在设置中改到 1..20 或关闭。
