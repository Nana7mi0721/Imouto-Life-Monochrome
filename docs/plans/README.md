# 设计方案与演进规划（docs/plans）

本目录用于存放项目的重大架构重构、功能演进、平台移植及 UX 优化设计方案（RFC/Plan）。

## 规划列表

| 文档 | 状态 | 涉及模块 | 主题与摘要 |
|---|---|---|---|
| [android_ui_and_interaction_optimization_plan.md](android_ui_and_interaction_optimization_plan.md) | **现行 · 待实施** | `wolf-game`, `Godot/GameView` | 安卓端触控交互优化与缺陷修复方案：存档空白退出 (OPT-01)、相册空白退出 (OPT-02)、返回标题按钮 (OPT-03)、存档翻页优化 (OPT-04)、选项框居中与加长 (OPT-05)、事件期快捷键门控 (BUG-06) |
| [new_features_ui_ux_design_spec.md](new_features_ui_ux_design_spec.md) | **现行 · 已落地（2026-12-09；验收修补 2026-12-10）** | `godot/scripts/GameView.gd`, `BacklogOverlay`, `QuickDock`, `QuickSettingsPanel`, `TouchFeedback`, `DisplayFilterLayer`, `savegame` | 黑白单色视觉约束下的五项新增前端：对话历史 Backlog、移动快捷栏、显示与辅助（护眼/缩放/自动存档槽）、纯净看图/长按快进/触控涟漪、损坏存档 `.prev` 回退；含反“程序员默认控件”红线与验收清单 |
| [code_review_167841a8_and_creative_optimization_roadmap.md](code_review_167841a8_and_creative_optimization_roadmap.md) | **现行 · 部分落地** | 全仓 | `167841a8` 无损差分 v2 验收报告 + 10 维度优化路线图（CI、包体、图集、内存、存档、操作、QoL 等）；2026-12-09 已落地 UI/UX、`.prev`、`media-raw` 多线程，2026-12-10 完成首轮验收修补，其余按 P0/P1 排期 |
