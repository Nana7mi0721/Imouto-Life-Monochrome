# 设计方案与演进规划（docs/plans）

本目录用于存放项目的重大架构重构、功能演进、平台移植及 UX 优化设计方案（RFC/Plan）。

> **本目录为本地工作区（`.gitignore` 屏蔽 `/docs/plans/`）**：表内“已入库”文件随仓库分发；
> “本地留存”文件只存在于本机，不随仓库分发，但其结论已登记在 CHANGELOG.md 与
> [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) 中。已收口的旧工单会直接删除，
> 不再保留可执行状态。

## 规划列表

| 文档 | 状态 | 涉及模块 | 主题与摘要 |
|---|---|---|---|
| [android_ui_and_interaction_optimization_plan.md](android_ui_and_interaction_optimization_plan.md) | **现行 · 待实施** | `wolf-game`, `Godot/GameView` | 安卓端触控交互优化与缺陷修复方案：存档空白退出 (OPT-01)、相册空白退出 (OPT-02)、返回标题按钮 (OPT-03)、存档翻页优化 (OPT-04)、选项框居中与加长 (OPT-05)、事件期快捷键门控 (BUG-06) |
| [new_features_ui_ux_design_spec.md](new_features_ui_ux_design_spec.md) | **现行 · 已落地（2026-12-09；验收修补 2026-12-10）** | `godot/scripts/GameView.gd`, `BacklogOverlay`, `QuickDock`, `QuickSettingsPanel`, `TouchFeedback`, `DisplayFilterLayer`, `savegame` | 黑白单色视觉约束下的五项新增前端：对话历史 Backlog、移动快捷栏、显示与辅助（护眼/缩放/自动存档槽）、纯净看图/长按快进/触控涟漪、损坏存档 `.prev` 回退；含反“程序员默认控件”红线与验收清单 |
| [code_review_167841a8_and_creative_optimization_roadmap.md](code_review_167841a8_and_creative_optimization_roadmap.md) | **现行 · 部分落地** | 全仓 | `167841a8` 无损差分 v2 验收报告 + 10 维度优化路线图（CI、包体、图集、内存、存档、操作、QoL 等）；2026-12-09 已落地 UI/UX、`.prev`、`media-raw` 多线程，2026-12-10 完成首轮验收修补，其余按 P0/P1 排期 |

## 本地留存的工单（不入库）

本目录下原本地留存的 **21** 份工单（含 `work_order_*.md` 与 `agent_workorder_ilm_latency_and_low1pct.md`）已统一移至本地 `.gitignore` 归档目录 `work/archive/work_orders/`，完整索引见该目录下的 `INDEX.md`（不随仓库分发）。

| 文件 | 本地归档位置 | 状态 | 主题 |
|---|---|---|---|
| `agent_workorder_ilm_latency_and_low1pct.md` | `work/archive/work_orders/` | 已归档（Godot 时期） | 延迟与 1% Low 尾帧优化、Android 子集收口；结论登记在 [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| `work_order_cross_platform_adaptations_p0_p1.md` | `work/archive/work_orders/` | 已收口 | T1–T6 跨平台适配 P0/P1；完成记录见 [../HANDOFF_M0.md](../HANDOFF_M0.md) §11.1 与 [../HANDOFF_PROGRESS.md](../HANDOFF_PROGRESS.md) |
| 其余 19 份 `work_order_*.md` | `work/archive/work_orders/` | 已归档 / 执行中（WO-M20） | 见本机 `work/archive/work_orders/INDEX.md` |

已删除的历史旧工单：`work_order_c87d9f8a_toolchain_streamline.md`（2026-12-19 打包工具链改造，已落地）、
`work_order_50fa53b2_ram_breakthrough_100.md`（RAM 降内存目标已被后续工单明确放弃）。
