# M8 前端 UI/UX 验收修补报告（`f6881207`）

- **修补日期**：2026-12-10
- **审查基线**：`f6881207 feat(frontend): add backlog, quick dock and save recovery`
- **审查输入**：`code_review_f6881207_m8_ui_ux_acceptance_report.md`
- **结论**：4 项 P1 与 3 项 P2 已全部定点修复，新增回归断言纳入 `frontend_ui.gd`；未创建 tag、Release 或上传发布资产。

## 1. 修复清单

| 编号 | 问题 | 修复 |
| :--- | :--- | :--- |
| P1-1 | 设置分段按钮激活态仍带描边，且粗细分层反转 | `_draw_label` 增加独立 `outline` 参数；激活态 `bold=true / outline=false`，非激活态 `bold=false / outline=true`，白底深墨字保持清晰 |
| P1-2 | 右下关闭按钮贴左、字号偏小且无悬停 | 改为 18px Bold 居中；增加 `_hover_close` 与 `INK_CTRL_FOCUS_BG` 悬停底色 |
| P1-3 | PC 隐藏 UI 的恢复提示被 `mobile` 提前返回吞掉 | `TouchFeedback.tick()/_draw()` 不再整体提前返回；涟漪与快进角标保持移动端限定，隐藏提示在桌面和移动端均计时 1.2 秒 |
| P1-4 | 快捷栏隐藏模式仍可盲点展开；展开态抬手未消费 | `handle_event` 在 `mode == 1` 时完全拒绝命中；新增 `set_mode()` 立即收起；展开态任何触控按下进入 `_touch_active`，拖动与抬手全周期消费 |
| P2-1 | 设置面板缺右键/双指关闭，存档页与标题页仍可呼出 | 补齐右键关闭和双指轻点关闭；`_open_quick_settings()` 拒绝标题页、存档页、原生子菜单与隐藏 UI |
| P2-2 | 连续相同台词在会话镜像中被吞 | 以“上一次 transcript 后缀 == 当前 transcript 前缀”的最大重叠增量追加；连续 `"……"` 与 200 条滚动窗口均不丢行，transcript 变短时保留旧会话段并开启新段 |
| P2-3 | 隐藏 UI 退出时跨帧左键可能被重新采样 | `_exit_hide_ui()` 在清理输入后设置 `_modal_release_guard = true` |

## 2. 回归覆盖

`godot/tests/frontend_ui.gd` 新增：

- 激活/非激活分段按钮的 outline 契约。
- 关闭按钮 18px Bold 居中契约、悬停、右键关闭、双指轻点关闭。
- 桌面端隐藏 UI 提示在 0.5 秒时仍活跃、1.2 秒后过期。
- 快捷栏隐藏模式热区失效、展开态按下与抬手均消费。
- 连续相同台词保留、读档后新会话段、200 条滚动窗口只丢最旧一行。
- 隐藏 UI 退出释放保护。
- 标题页、存档页、原生子菜单与隐藏 UI 的设置面板互斥。

## 3. 验证

- `cargo test -q -p wolf-game --lib`：389 passed。
- `cargo fmt --all -- --check`、`cargo clippy -q -p wolf-game -p wolf-gdext --all-targets -- -D warnings`、`git diff --check`：通过。
- `godot/tests/frontend_ui.gd`：`failures=0`。
- `godot/tests/backlog_overlay.gd`：`failures=0`。
- `godot/tests/frontend_integration.gd`（真实存档）：`failures=0`。
- `godot/tests/frontend_touch_routing.gd`（真实存档）：`failures=0`。
- 5 套 Python 单测：22 tests PASS。
- 17 个 Shell 脚本 `bash -n`：PASS。
- `bash tools/smoke-godot.sh`：exit 0，`pictures=4 sprites=4`。
- `WOLF_DATA_ROOT="$PWD/work/Data" ./target/debug/wolf-cli.exe verify`：PASS 64 / 1 SKIP。

## 4. 边界

- Android GLES3 / iOS Metal 的护眼滤镜观感、纯白/纯黑夜场景的可读性、刘海/挖孔/Home Bar 的实际安全区数值仍需实机确认。
- “仅跳过已读”仍等待已读记录后端，设置面板继续隐藏该行。
- 本轮未执行发布流程。
